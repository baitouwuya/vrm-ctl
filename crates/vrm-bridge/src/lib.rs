pub mod il2cpp;
pub mod ops;

use anyhow::{anyhow, bail, Result};
use il2cpp::{Il2CppApi, Il2CppObject, MethodInfo};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vrm_protocol::{
    session_dir, session_file_for_pid, BridgeSessionInfo, RpcRequest, RpcResponse,
    DEFAULT_BRIDGE_PORT, PROTOCOL_VERSION,
};

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static DRAINING: AtomicBool = AtomicBool::new(false);
static MAIN_HOOK_READY: AtomicBool = AtomicBool::new(false);
static FRAME_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_UPDATE_MS: AtomicU64 = AtomicU64::new(0);
static LAST_AVATAR_EDITOR_PTR: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_PTR: AtomicUsize = AtomicUsize::new(0);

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
    platform::unity_hwnd()
}

pub fn is_main_loop_hooked() -> bool {
    MAIN_HOOK_READY.load(Ordering::Acquire)
        || ORIG_UPDATE_PTR.load(Ordering::Acquire) != 0
        || platform::unity_hwnd() != 0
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

    platform::wake_main_thread();

    let deadline = Instant::now() + Duration::from_secs(30);
    let rekick_interval = Duration::from_millis(600);

    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        let wait_for = remaining.min(rekick_interval);

        let guard = slot
            .state
            .lock()
            .map_err(|_| anyhow!("ScopedJob mutex poisoned"))?;
        let (mut guard, _) = slot
            .cvar
            .wait_timeout_while(guard, wait_for, |st| !matches!(st, JobState::Done))
            .map_err(|_| anyhow!("ScopedJob condvar poisoned"))?;

        if matches!(*guard, JobState::Done) {
            break;
        }

        if Instant::now() >= deadline {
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
                    break;
                }
                JobState::Done => break,
            }
        }

        let still_pending = matches!(*guard, JobState::Pending(_));
        drop(guard);
        if still_pending {
            // Re-kick the main thread periodically while Pending so a job enqueued <500ms after
            // the last AvatarEditor.Update tick cannot stall if the frame timer pauses / App-Naps.
            platform::wake_main_thread();
        }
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
    if let Err(e) = platform::install_hooks() {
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
    let now_ms = now_epoch_ms();
    let info = BridgeSessionInfo {
        pid,
        port,
        protocol_version: PROTOCOL_VERSION.to_string(),
        started_unix_ms: now_ms,
        dll_path: platform::current_dll_path(),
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

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ptr;
    use std::sync::atomic::AtomicIsize;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_READWRITE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, FindWindowExW, GetWindowThreadProcessId, PostMessageW, SetWindowLongPtrW,
        GWLP_WNDPROC, WM_APP, WNDPROC,
    };

    const WM_BRIDGE_EXEC: u32 = WM_APP + 0x565;

    static UNITY_HWND: AtomicIsize = AtomicIsize::new(0);
    static ORIG_WNDPROC: AtomicIsize = AtomicIsize::new(0);
    static SELF_HMODULE: AtomicUsize = AtomicUsize::new(0);

    pub fn unity_hwnd() -> isize {
        UNITY_HWND.load(Ordering::Acquire)
    }

    pub fn wake_main_thread() {
        let hwnd_val = UNITY_HWND.load(Ordering::Acquire);
        if hwnd_val != 0 {
            unsafe {
                PostMessageW(hwnd_val as HWND, WM_BRIDGE_EXEC, 0, 0);
            }
        }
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

    pub fn install_hooks() -> Result<()> {
        // Wait up to 60s for GameAssembly.dll + UnityWndClass + AvatarEditor class
        let deadline = Instant::now() + Duration::from_secs(60);
        let hwnd = loop {
            if let Some(h) = find_process_unity_window() {
                break h;
            }
            if Instant::now() >= deadline {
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
                            MAIN_HOOK_READY.store(true, Ordering::Release);
                            break a;
                        }
                    }
                }
            }
            if Instant::now() >= deadline {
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

    pub fn current_dll_path() -> String {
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
}

#[cfg(windows)]
pub use platform::DllMain;

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::ffi::{c_char, c_int, c_long, c_void, CStr, CString};
    use std::ptr;

    const SC_PAGESIZE: c_int = 29;
    const PROT_READ: c_int = 1;
    const PROT_WRITE: c_int = 2;
    const VM_PROT_WRITE: c_int = 2;
    const VM_REGION_BASIC_INFO_64: c_int = 9;
    const VM_REGION_BASIC_INFO_COUNT_64: u32 = 9;
    const KERN_SUCCESS: c_int = 0;

    #[repr(C)]
    struct DlInfo {
        dli_fname: *const c_char,
        dli_fbase: *mut c_void,
        dli_sname: *const c_char,
        dli_saddr: *mut c_void,
    }

    extern "C" {
        static _dispatch_main_q: c_void;
        fn dispatch_async_f(
            queue: *const c_void,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
        fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
        fn sysconf(name: c_int) -> c_long;
        fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int;
        static mach_task_self_: u32;
        fn mach_vm_region(
            target_task: u32,
            address: *mut u64,
            size: *mut u64,
            flavor: c_int,
            info: *mut i32,
            info_cnt: *mut u32,
            object_name: *mut u32,
        ) -> c_int;
        fn unsetenv(name: *const c_char) -> c_int;
        fn setenv(name: *const c_char, value: *const c_char, overwrite: c_int) -> c_int;
    }

    pub fn unity_hwnd() -> isize {
        0
    }

    extern "C" fn macos_main_queue_wake(_ctx: *mut c_void) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // Only drain directly from the Cocoa main queue if AvatarEditor.Update has not ticked
            // recently (>500ms), e.g. initial wake or paused frame timer.
            let last_upd = LAST_UPDATE_MS.load(Ordering::Relaxed);
            if last_upd == 0 || now_epoch_ms().saturating_sub(last_upd) > 500 {
                drain_jobs();
            }
        }));
    }

    pub fn wake_main_thread() {
        unsafe {
            dispatch_async_f(
                ptr::addr_of!(_dispatch_main_q),
                ptr::null_mut(),
                macos_main_queue_wake,
            );
        }
    }

    fn patch_method_pointer(slot: *mut usize, hook_addr: usize, module_base: usize) -> bool {
        unsafe {
            let cur_fn = ptr::read_volatile(slot);
            if cur_fn == hook_addr {
                return true;
            }
            if cur_fn == 0 {
                return false;
            }
            let mut dl_info = DlInfo {
                dli_fname: ptr::null(),
                dli_fbase: ptr::null_mut(),
                dli_sname: ptr::null(),
                dli_saddr: ptr::null_mut(),
            };
            if dladdr(cur_fn as *const c_void, &mut dl_info) == 0
                || dl_info.dli_fbase as usize != module_base
            {
                return false;
            }

            let raw_ps = sysconf(SC_PAGESIZE);
            let page_size = if raw_ps > 0 { raw_ps as usize } else { 16384 };
            let slot_addr = slot as usize;
            let page_start = slot_addr & !(page_size - 1);

            let mut region_addr = page_start as u64;
            let mut region_size: u64 = 0;
            let mut info_buf = [0i32; 9];
            let mut info_cnt = VM_REGION_BASIC_INFO_COUNT_64;
            let mut object_name: u32 = 0;
            let kr = mach_vm_region(
                mach_task_self_,
                &mut region_addr,
                &mut region_size,
                VM_REGION_BASIC_INFO_64,
                info_buf.as_mut_ptr(),
                &mut info_cnt,
                &mut object_name,
            );
            let orig_prot = if kr == KERN_SUCCESS
                && (region_addr as usize) <= slot_addr
                && (region_addr as usize).saturating_add(region_size as usize)
                    >= slot_addr + std::mem::size_of::<usize>()
            {
                Some(info_buf[0])
            } else {
                None
            };

            let needs_mprotect = match orig_prot {
                Some(prot) => (prot & VM_PROT_WRITE) == 0,
                None => true,
            };

            if needs_mprotect
                && mprotect(page_start as *mut c_void, page_size, PROT_READ | PROT_WRITE) != 0
            {
                return false;
            }

            ORIG_UPDATE_PTR.store(cur_fn, Ordering::Release);
            ptr::write_volatile(slot, hook_addr);

            if needs_mprotect {
                if let Some(prot) = orig_prot {
                    let _ = mprotect(page_start as *mut c_void, page_size, prot);
                }
            }
            true
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ProbeOutcome {
        NotReady,
        Ready,
    }

    struct ProbeSync {
        state: Mutex<Option<ProbeOutcome>>,
        cvar: Condvar,
    }

    extern "C" fn macos_init_probe(ctx: *mut c_void) {
        let sync: Arc<ProbeSync> = unsafe { *Box::from_raw(ctx as *mut Arc<ProbeSync>) };
        let outcome = catch_unwind(AssertUnwindSafe(|| -> ProbeOutcome {
            let Ok(a) = il2cpp::api() else {
                return ProbeOutcome::NotReady;
            };
            unsafe {
                let dom = (a.domain_get)();
                if dom.is_null() {
                    return ProbeOutcome::NotReady;
                }
                // Wait until Unity's own il2cpp_init() has attached the main thread and loaded
                // assemblies so we never race with IL2CPP startup.
                if (a.thread_current)().is_null() {
                    return ProbeOutcome::NotReady;
                }
                let mut asm_count = 0usize;
                let asms = (a.domain_get_assemblies)(dom, &mut asm_count);
                if asms.is_null() || asm_count == 0 {
                    return ProbeOutcome::NotReady;
                }
            }
            let Ok(ae_cls) =
                a.find_class("VRoidStudio", "VRoidStudio.GUI.AvatarEditor.AvatarEditor")
            else {
                return ProbeOutcome::NotReady;
            };
            let Ok(upd_m) = a.find_method(ae_cls, "Update", 0) else {
                return ProbeOutcome::NotReady;
            };

            let hook_addr = hook_avatar_editor_update as *const () as usize;
            if !patch_method_pointer(upd_m as *mut usize, hook_addr, a.module_base) {
                return ProbeOutcome::NotReady;
            }
            MAIN_HOOK_READY.store(true, Ordering::Release);
            ops::state::ensure_background(a);
            ProbeOutcome::Ready
        }))
        .unwrap_or(ProbeOutcome::NotReady);

        if let Ok(mut guard) = sync.state.lock() {
            *guard = Some(outcome);
            sync.cvar.notify_all();
        };
    }

    pub fn install_hooks() -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(60);

        // Phase 1 (background thread, zero IL2CPP calls): wait until UnityPlayer dlopens GameAssembly.dylib.
        loop {
            if il2cpp::is_game_assembly_loaded() {
                break;
            }
            if Instant::now() >= deadline {
                bail!("Timed out waiting for GameAssembly.dylib to load");
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        // Phase 2: run IL2CPP readiness checks and AvatarEditor::Update patching exclusively on
        // the Cocoa/Unity main thread via GCD main queue so we never race with PlayerMain / il2cpp_init().
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                bail!("Timed out waiting for IL2CPP AvatarEditor::Update on macOS main thread");
            }

            let sync = Arc::new(ProbeSync {
                state: Mutex::new(None),
                cvar: Condvar::new(),
            });
            let ctx = Box::into_raw(Box::new(Arc::clone(&sync))) as *mut c_void;
            unsafe {
                dispatch_async_f(ptr::addr_of!(_dispatch_main_q), ctx, macos_init_probe);
            }

            let guard = sync
                .state
                .lock()
                .map_err(|_| anyhow!("macOS init probe mutex poisoned"))?;
            let (guard, timeout_res) = sync
                .cvar
                .wait_timeout_while(guard, remaining, |st| st.is_none())
                .map_err(|_| anyhow!("macOS init probe condvar poisoned"))?;

            match *guard {
                Some(ProbeOutcome::Ready) => return Ok(()),
                Some(ProbeOutcome::NotReady) => {
                    drop(guard);
                    std::thread::sleep(Duration::from_millis(100));
                }
                None => {
                    if timeout_res.timed_out() || Instant::now() >= deadline {
                        bail!("Timed out waiting for Cocoa/Unity main queue during bridge init");
                    }
                }
            }
        }
    }

    pub fn current_dll_path() -> String {
        let mut info = DlInfo {
            dli_fname: ptr::null(),
            dli_fbase: ptr::null_mut(),
            dli_sname: ptr::null(),
            dli_saddr: ptr::null_mut(),
        };
        unsafe {
            if dladdr(current_dll_path as *const () as *const c_void, &mut info) != 0
                && !info.dli_fname.is_null()
            {
                return CStr::from_ptr(info.dli_fname)
                    .to_string_lossy()
                    .into_owned();
            }
        }
        String::new()
    }

    fn scrub_dyld_insert_libraries() {
        let Ok(raw) = std::env::var("DYLD_INSERT_LIBRARIES") else {
            return;
        };
        let kept: Vec<&str> = raw
            .split(':')
            .filter(|entry| {
                let t = entry.trim();
                !t.is_empty() && !t.to_ascii_lowercase().contains("vrm_bridge")
            })
            .collect();
        unsafe {
            if kept.is_empty() {
                let _ = unsetenv(b"DYLD_INSERT_LIBRARIES\0".as_ptr() as *const c_char);
            } else if let Ok(val) = CString::new(kept.join(":")) {
                let _ = setenv(
                    b"DYLD_INSERT_LIBRARIES\0".as_ptr() as *const c_char,
                    val.as_ptr(),
                    1,
                );
            }
        }
    }

    fn should_activate_in_current_process() -> bool {
        if let Ok(force) = std::env::var("VRM_BRIDGE_FORCE") {
            let v = force.trim();
            if v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes") {
                return true;
            }
        }
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let Some(name) = exe.file_name().and_then(|s| s.to_str()) else {
            return false;
        };
        let lower = name.to_ascii_lowercase();
        lower == "vroid studio" || lower == "vroidstudio"
    }

    extern "C" fn bridge_ctor() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if INITIALIZED.swap(true, Ordering::SeqCst) {
                return;
            }
            // Scrub DYLD_INSERT_LIBRARIES while still single-threaded before main() so any child
            // processes spawned by VRoid Studio do not inherit libvrm_bridge.dylib.
            scrub_dyld_insert_libraries();
            if !should_activate_in_current_process() {
                return;
            }
            let _ = std::thread::Builder::new()
                .name("vrm-bridge".into())
                .spawn(bridge_worker);
        }));
    }

    #[used]
    #[link_section = "__DATA,__mod_init_func"]
    static BRIDGE_CTOR: extern "C" fn() = bridge_ctor;
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use super::*;

    pub fn unity_hwnd() -> isize {
        0
    }

    pub fn wake_main_thread() {}

    pub fn install_hooks() -> Result<()> {
        bail!("Unsupported platform for vrm-bridge")
    }

    pub fn current_dll_path() -> String {
        String::new()
    }
}
