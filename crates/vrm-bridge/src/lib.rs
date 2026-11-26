pub mod il2cpp;
pub mod ops;

use anyhow::{anyhow, bail, Result};
use il2cpp::{Il2CppApi, Il2CppObject, MethodInfo};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use vrm_protocol::{
    session_dir, session_file_for_pid, BridgeSessionInfo, RpcRequest, RpcResponse,
    DEFAULT_BRIDGE_PORT, PROTOCOL_VERSION,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_READWRITE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, FindWindowExW, GetWindowThreadProcessId, PostMessageW, SetWindowLongPtrW,
    GWLP_WNDPROC, WM_APP, WNDPROC,
};

const WM_BRIDGE_EXEC: u32 = WM_APP + 0x565;

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static DRAINING: AtomicBool = AtomicBool::new(false);
static FRAME_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_UPDATE_MS: AtomicU64 = AtomicU64::new(0);
static LAST_AVATAR_EDITOR_PTR: AtomicUsize = AtomicUsize::new(0);
static UNITY_HWND: AtomicIsize = AtomicIsize::new(0);
static ORIG_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static ORIG_UPDATE_PTR: AtomicUsize = AtomicUsize::new(0);
static SELF_HMODULE: AtomicUsize = AtomicUsize::new(0);

type ErasedCallback = Box<dyn FnOnce(&Il2CppApi) + Send>;

enum JobState {
    Pending(ErasedCallback),
    Running,
    Done,
}

struct ScopedJob {
    state: Mutex<JobState>,
    cvar: Condvar,
}

static JOB_QUEUE: Mutex<VecDeque<Arc<ScopedJob>>> = Mutex::new(VecDeque::new());

pub fn frame_count() -> u64 {
    FRAME_COUNT.load(Ordering::Relaxed)
}

pub fn last_avatar_editor() -> *mut Il2CppObject {
    LAST_AVATAR_EDITOR_PTR.load(Ordering::Acquire) as *mut Il2CppObject
}

pub fn set_last_avatar_editor(obj: *mut Il2CppObject) {
    LAST_AVATAR_EDITOR_PTR.store(obj as usize, Ordering::Release);
}

pub fn unity_hwnd() -> isize {
    UNITY_HWND.load(Ordering::Acquire)
}

pub fn run_on_main_thread<'a, T, F>(f: F) -> Result<T>
where
    T: Send,
    F: FnOnce(&Il2CppApi) -> Result<T> + Send + 'a,
{
    let mut output: Option<Result<T>> = None;
    let out_ptr: usize = &mut output as *mut Option<Result<T>> as usize;

    let boxed_a: Box<dyn FnOnce(&Il2CppApi) + Send + 'a> = Box::new(move |api| {
        let res = match catch_unwind(AssertUnwindSafe(|| f(api))) {
            Ok(r) => r,
            Err(_) => Err(anyhow!("Panic caught inside main-thread callback")),
        };
        unsafe {
            *(out_ptr as *mut Option<Result<T>>) = Some(res);
        }
    });
    // Sound because we guarantee below that `boxed_static` is either reclaimed & dropped on
    // timeout before returning, or awaited until `JobState::Done` before `'a` ends.
    let boxed_static: ErasedCallback = unsafe { std::mem::transmute(boxed_a) };

    let slot = Arc::new(ScopedJob {
        state: Mutex::new(JobState::Pending(boxed_static)),
        cvar: Condvar::new(),
    });

    {
        let mut q = JOB_QUEUE
            .lock()
            .map_err(|_| anyhow!("Main-thread job queue poisoned"))?;
        if q.len() >= 128 {
            bail!("QUEUE_FULL: too many pending main-thread commands");
        }
        q.push_back(Arc::clone(&slot));
    }

    let hwnd_val = UNITY_HWND.load(Ordering::Acquire);
    if hwnd_val != 0 {
        unsafe {
            PostMessageW(hwnd_val as HWND, WM_BRIDGE_EXEC, 0, 0);
        }
    }

    let guard = slot
        .state
        .lock()
        .map_err(|_| anyhow!("ScopedJob mutex poisoned"))?;
    let (mut guard, timeout_res) = slot
        .cvar
        .wait_timeout_while(guard, Duration::from_secs(30), |st| {
            !matches!(st, JobState::Done)
        })
        .map_err(|_| anyhow!("ScopedJob condvar poisoned"))?;

    if timeout_res.timed_out() {
        match std::mem::replace(&mut *guard, JobState::Done) {
            JobState::Pending(unused_cb) => {
                drop(unused_cb);
                return Err(anyhow!(
                    "MAIN_THREAD_TIMEOUT: VRoid main thread did not respond within 30s"
                ));
            }
            JobState::Running => {
                // Already executing on main thread: MUST wait for completion to preserve 'a soundness!
                *guard = JobState::Running;
                guard = slot
                    .cvar
                    .wait_while(guard, |st| !matches!(st, JobState::Done))
                    .map_err(|_| anyhow!("ScopedJob condvar poisoned"))?;
                drop(guard);
            }
            JobState::Done => {}
        }
    } else {
        drop(guard);
    }

    output.unwrap_or_else(|| Err(anyhow!("Main-thread job finished without result")))
}

fn drain_jobs() {
    if DRAINING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _guard = scopeguard_reset();
    let Ok(api) = il2cpp::api() else {
        return;
    };
    let _ = api.ensure_thread_attached();
    ops::state::ensure_background(api);

    loop {
        let next_slot = {
            let Ok(mut q) = JOB_QUEUE.lock() else {
                break;
            };
            q.pop_front()
        };
        let Some(slot) = next_slot else {
            break;
        };
        let maybe_cb = {
            let Ok(mut st) = slot.state.lock() else {
                continue;
            };
            match std::mem::replace(&mut *st, JobState::Running) {
                JobState::Pending(cb) => Some(cb),
                other => {
                    *st = other;
                    None
                }
            }
        };
        if let Some(cb) = maybe_cb {
            cb(api);
            if let Ok(mut st) = slot.state.lock() {
                *st = JobState::Done;
                slot.cvar.notify_all();
            }
        }
    }
}

struct ResetDraining;
impl Drop for ResetDraining {
    fn drop(&mut self) {
        DRAINING.store(false, Ordering::Release);
    }
}
fn scopeguard_reset() -> ResetDraining {
    ResetDraining
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

unsafe extern "system-unwind" fn bridge_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_BRIDGE_EXEC {
        // Only drain from WndProc if AvatarEditor.Update has not ticked recently (>500ms),
        // e.g. initial wake of an unfocused window! During normal frames, draining exclusively
        // inside AvatarEditor.Update avoids re-entering Unity/UI mid-frame message pumps.
        let last_upd = LAST_UPDATE_MS.load(Ordering::Relaxed);
        if last_upd == 0 || now_epoch_ms().saturating_sub(last_upd) > 500 {
            drain_jobs();
        }
        return 0;
    }
    let orig = ORIG_WNDPROC.load(Ordering::Acquire);
    if orig != 0 {
        let proc_fn: WNDPROC = std::mem::transmute(orig);
        CallWindowProcW(proc_fn, hwnd, msg, wparam, lparam)
    } else {
        0
    }
}

unsafe extern "C-unwind" fn hook_avatar_editor_update(
    this: *mut Il2CppObject,
    method: *const MethodInfo,
) {
    if !this.is_null() {
        set_last_avatar_editor(this);
    }
    FRAME_COUNT.fetch_add(1, Ordering::Relaxed);
    LAST_UPDATE_MS.store(now_epoch_ms(), Ordering::Relaxed);
    let orig = ORIG_UPDATE_PTR.load(Ordering::Acquire);
    if orig != 0 {
        let orig_fn: unsafe extern "C-unwind" fn(*mut Il2CppObject, *const MethodInfo) =
            std::mem::transmute(orig);
        orig_fn(this, method);
    }
    drain_jobs();
}

fn find_process_unity_window() -> Option<HWND> {
    let my_pid = std::process::id();
    let cls_wide: Vec<u16> = "UnityWndClass\0".encode_utf16().collect();
    let mut cur: HWND = ptr::null_mut();
    unsafe {
        loop {
            cur = FindWindowExW(ptr::null_mut(), cur, cls_wide.as_ptr(), ptr::null());
            if cur.is_null() {
                return None;
            }
            let mut win_pid: u32 = 0;
            GetWindowThreadProcessId(cur, &mut win_pid);
            if win_pid == my_pid {
                return Some(cur);
            }
        }
    }
}

fn install_hooks() -> Result<()> {
    // Wait up to 60s for GameAssembly.dll + UnityWndClass + AvatarEditor class
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let hwnd = loop {
        if let Some(h) = find_process_unity_window() {
            break h;
        }
        if std::time::Instant::now() >= deadline {
            bail!("Timed out waiting for UnityWndClass window");
        }
        std::thread::sleep(Duration::from_millis(100));
    };

    unsafe {
        let prev = SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            bridge_wndproc as *const () as usize as isize,
        );
        if prev != 0 {
            ORIG_WNDPROC.store(prev, Ordering::Release);
            UNITY_HWND.store(hwnd as isize, Ordering::Release);
        }
    }

    // Wait until IL2CPP domain & AvatarEditor class are ready
    let api = loop {
        if let Ok(a) = il2cpp::api() {
            if a.ensure_thread_attached().is_ok() {
                if let Ok(ae_cls) =
                    a.find_class("VRoidStudio", "VRoidStudio.GUI.AvatarEditor.AvatarEditor")
                {
                    if let Ok(upd_m) = a.find_method(ae_cls, "Update", 0) {
                        unsafe {
                            let slot = upd_m as *mut usize;
                            let cur_fn = *slot;
                            let hook_addr = hook_avatar_editor_update as *const () as usize;
                            if cur_fn != 0
                                && cur_fn != hook_addr
                                && cur_fn > a.module_base
                                && cur_fn < a.module_base + 0x1000_0000
                            {
                                let mut old_prot: u32 = 0;
                                if VirtualProtect(
                                    slot as *const _,
                                    std::mem::size_of::<usize>(),
                                    PAGE_READWRITE,
                                    &mut old_prot,
                                ) != 0
                                {
                                    ORIG_UPDATE_PTR.store(cur_fn, Ordering::Release);
                                    *slot = hook_addr;
                                    let mut dummy: u32 = 0;
                                    let _ = VirtualProtect(
                                        slot as *const _,
                                        std::mem::size_of::<usize>(),
                                        old_prot,
                                        &mut dummy,
                                    );
                                }
                            }
                        }
                        break a;
                    }
                }
            }
        }
        if std::time::Instant::now() >= deadline {
            bail!("Timed out waiting for IL2CPP AvatarEditor::Update");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let _ = api;

    // Trigger initial wake on main thread so RunInBackground is enabled immediately
    let _ = run_on_main_thread(|a| {
        ops::state::ensure_background(a);
        Ok(())
    });

    Ok(())
}

fn current_dll_path() -> String {
    let hmod = SELF_HMODULE.load(Ordering::Acquire);
    if hmod == 0 {
        return String::new();
    }
    let mut buf = vec![0u16; 1024];
    unsafe {
        let len = windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(
            hmod as _,
            buf.as_mut_ptr(),
            buf.len() as u32,
        ) as usize;
        if len > 0 && len < buf.len() {
            return String::from_utf16_lossy(&buf[..len]);
        }
    }
    String::new()
}

fn handle_client(stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let reader = BufReader::new(stream);
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<RpcRequest>(trimmed) {
            Ok(req) => match catch_unwind(AssertUnwindSafe(|| {
                ops::dispatch_rpc(&req.method, &req.params)
            })) {
                Ok(Ok(val)) => RpcResponse::success(req.id, val),
                Ok(Err(err)) => {
                    let msg = err.to_string();
                    let code = msg
                        .split(':')
                        .next()
                        .filter(|s| {
                            !s.is_empty()
                                && s.chars().all(|c| c.is_ascii_uppercase() || c == '_')
                        })
                        .unwrap_or("OPERATION_ERROR")
                        .to_string();
                    RpcResponse::failure(req.id, code, msg)
                }
                Err(_) => RpcResponse::failure(req.id, "PANIC", "Bridge handler panicked"),
            },
            Err(e) => RpcResponse::failure(0, "BAD_REQUEST", format!("Invalid JSON RPC: {e}")),
        };
        if let Ok(mut out) = serde_json::to_string(&resp) {
            out.push('\n');
            if writer.write_all(out.as_bytes()).is_err() || writer.flush().is_err() {
                break;
            }
        }
    }
}

fn bridge_worker() {
    if let Err(e) = install_hooks() {
        let _ = std::fs::create_dir_all(session_dir());
        let _ = std::fs::write(
            session_dir().join(format!("bridge-error-{}.log", std::process::id())),
            format!("{e:#}\n"),
        );
        return;
    }

    let mut bound: Option<(TcpListener, u16)> = None;
    for port in DEFAULT_BRIDGE_PORT..(DEFAULT_BRIDGE_PORT + 32) {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
            bound = Some((listener, port));
            break;
        }
    }
    let Some((listener, port)) = bound else {
        return;
    };

    let pid = std::process::id();
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let info = BridgeSessionInfo {
        pid,
        port,
        protocol_version: PROTOCOL_VERSION.to_string(),
        started_unix_ms: now_ms,
        dll_path: current_dll_path(),
    };
    let _ = std::fs::create_dir_all(session_dir());
    if let Ok(json_bytes) = serde_json::to_vec_pretty(&info) {
        let _ = std::fs::write(session_file_for_pid(pid), json_bytes);
    }

    for incoming in listener.incoming() {
        if let Ok(stream) = incoming {
            std::thread::spawn(move || handle_client(stream));
        }
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllMain(
    hinst_dll: *mut std::ffi::c_void,
    fdw_reason: u32,
    _lpv_reserved: *mut std::ffi::c_void,
) -> i32 {
    // DLL_PROCESS_ATTACH == 1
    if fdw_reason == 1 && !INITIALIZED.swap(true, Ordering::SeqCst) {
        SELF_HMODULE.store(hinst_dll as usize, Ordering::Release);
        std::thread::spawn(bridge_worker);
    }
    1
}
