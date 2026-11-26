use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use vrm_protocol::{
    session_dir, session_file_for_pid, BridgeSessionInfo, RpcRequest, RpcResponse,
    DEFAULT_BRIDGE_PORT, PROTOCOL_VERSION,
};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW, Process32NextW,
    MODULEENTRY32W, PROCESSENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, CreateRemoteThread, OpenProcess, TerminateProcess, WaitForSingleObject,
    CREATE_NEW_PROCESS_GROUP, PROCESS_CREATE_THREAD, PROCESS_INFORMATION,
    PROCESS_QUERY_INFORMATION, PROCESS_TERMINATE, PROCESS_VM_OPERATION, PROCESS_VM_READ,
    PROCESS_VM_WRITE, STARTUPINFOW,
};

static NEXT_REQ_ID: AtomicU64 = AtomicU64::new(1);

#[allow(dead_code)]
pub struct BridgeClient {
    pub pid: u32,
    pub port: u16,
    pub bridge_protocol_version: Option<String>,
    stream: TcpStream,
}

impl BridgeClient {
    pub fn connect_to_port(pid: u32, port: u16, timeout: Duration) -> Result<Self> {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let stream = TcpStream::connect_timeout(&addr, timeout)?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(200)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
        Ok(Self {
            pid,
            port,
            bridge_protocol_version: None,
            stream,
        })
    }

    pub fn protocol_compatible(&self) -> bool {
        self.bridge_protocol_version.as_deref() == Some(PROTOCOL_VERSION)
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.call_on_stream(&self.stream, method, params)
    }

    fn call_on_stream(&self, mut stream: &TcpStream, method: &str, params: Value) -> Result<Value> {
        let id = NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed);
        let req = RpcRequest {
            id,
            method: method.to_string(),
            params,
        };
        let mut payload = serde_json::to_string(&req)?;
        payload.push('\n');
        stream.write_all(payload.as_bytes())?;
        stream.flush()?;

        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            bail!("Bridge closed connection unexpectedly (VRoid Studio may have exited)");
        }
        let resp: RpcResponse =
            serde_json::from_str(line.trim()).context("Failed to parse bridge RPC response")?;
        if resp.ok {
            Ok(resp.result.unwrap_or(Value::Null))
        } else if let Some(err) = resp.error {
            bail!("[{}] {}", err.code, err.message);
        } else {
            bail!("Bridge returned unknown error");
        }
    }

    fn call_with_timeout(
        &self,
        method: &str,
        params: Value,
        read_timeout: Duration,
    ) -> Result<Value> {
        let stream = self
            .stream
            .try_clone()
            .context("Failed to clone bridge stream for bounded RPC")?;
        stream
            .set_read_timeout(Some(read_timeout))
            .context("Failed to set bounded bridge read timeout")?;
        stream
            .set_write_timeout(Some(Duration::from_secs(15)))
            .context("Failed to set bridge write timeout")?;
        self.call_on_stream(&stream, method, params)
    }

    /// Request a clean quit, with an explicit process-level fallback only for discard mode.
    pub fn quit_with_fallback(&self, discard: bool) -> Result<Value> {
        let grace = if discard {
            Duration::from_millis(1500)
        } else {
            Duration::from_secs(5)
        };
        self.quit_with_fallback_grace(discard, grace)
    }

    /// Request a clean quit with a caller-specified graceful exit wait window.
    pub fn quit_with_fallback_grace(&self, discard: bool, grace: Duration) -> Result<Value> {
        let pid = self.pid;
        let rpc_result = self.call_with_timeout(
            "quit",
            json!({ "discard": discard }),
            Duration::from_secs(38),
        );

        match rpc_result {
            Ok(mut result) => {
                if wait_for_pid_exit(pid, grace) {
                    remove_stale_session_file(pid);
                    enrich_quit_result(&mut result, pid, false, true);
                    return Ok(result);
                }

                if !discard {
                    bail!("QUIT_NOT_EXITED: VRoid Studio did not exit after quit RPC (pid={pid})");
                }

                terminate_pid_and_wait(pid)?;
                remove_stale_session_file(pid);
                Ok(json!({
                    "quitting": true,
                    "pid": pid,
                    "exited": true,
                    "terminated_by_fallback": true,
                    "reason": "process_remained_alive_after_quit_rpc"
                }))
            }
            Err(err) if !discard => Err(err),
            Err(err) => {
                let bridge_error = err.to_string();
                let was_running = is_vroid_pid_running(pid);
                if was_running {
                    terminate_pid_and_wait(pid)?;
                }
                remove_stale_session_file(pid);
                let mut result = json!({
                    "quitting": true,
                    "pid": pid,
                    "exited": true,
                    "terminated_by_fallback": was_running,
                    "bridge_error": bridge_error
                });
                if !was_running {
                    result["reason"] = json!("process_already_exited_after_quit_rpc_error");
                }
                Ok(result)
            }
        }
    }
}

fn bridge_error_log_path(pid: u32) -> PathBuf {
    session_dir().join(format!("bridge-error-{pid}.log"))
}

fn tail_text(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = chars.len().saturating_sub(max_chars);
    chars[start..].iter().collect::<String>().trim().to_string()
}

fn bridge_error_log_tail(pid: u32) -> Option<String> {
    let path = bridge_error_log_path(pid);
    let text = std::fs::read_to_string(path).ok()?;
    let tail = tail_text(&text, 4096);
    (!tail.is_empty()).then_some(tail)
}

fn bridge_timeout_detail(pid: u32) -> String {
    match bridge_error_log_tail(pid) {
        Some(tail) => format!(
            "; bridge log {}:\n{}",
            bridge_error_log_path(pid).display(),
            tail
        ),
        None => format!(
            "; no bridge error log found at {}",
            bridge_error_log_path(pid).display()
        ),
    }
}

fn is_vroid_pid_running(pid: u32) -> bool {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        CloseHandle(handle);
        true
    }
}

fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while is_vroid_pid_running(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

fn terminate_pid_and_wait(pid: u32) -> Result<()> {
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            bail!("PROCESS_TERMINATE_FAILED: OpenProcess(pid={pid}) failed");
        }
        let ok = TerminateProcess(handle, 1);
        CloseHandle(handle);
        if ok == 0 {
            bail!("PROCESS_TERMINATE_FAILED: TerminateProcess(pid={pid}) failed");
        }
    }

    if !wait_for_pid_exit(pid, Duration::from_secs(5)) {
        bail!("PROCESS_TERMINATE_TIMEOUT: VRoid Studio pid={pid} remained alive after fallback termination");
    }
    Ok(())
}

fn remove_stale_session_file(pid: u32) {
    if !is_vroid_pid_running(pid) {
        let _ = std::fs::remove_file(session_file_for_pid(pid));
    }
}

fn enrich_quit_result(result: &mut Value, pid: u32, terminated_by_fallback: bool, exited: bool) {
    if let Some(obj) = result.as_object_mut() {
        obj.insert("pid".into(), json!(pid));
        obj.insert("exited".into(), json!(exited));
        obj.insert(
            "terminated_by_fallback".into(),
            json!(terminated_by_fallback),
        );
    }
}

pub fn find_vroid_exe() -> Result<PathBuf> {
    if let Ok(env_path) = std::env::var("VROID_STUDIO_EXE") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Ok(p);
        }
    }

    // Check %LOCALAPPDATA%\Programs\VRoidStudio\<ver>\VRoidStudio.exe
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(&local_app)
            .join("Programs")
            .join("VRoidStudio");
        if base.is_dir() {
            let direct = base.join("VRoidStudio.exe");
            if direct.is_file() {
                return Ok(direct);
            }
            if let Ok(entries) = std::fs::read_dir(&base) {
                let mut candidates: Vec<PathBuf> = entries
                    .filter_map(|e| e.ok())
                    .map(|e| e.path().join("VRoidStudio.exe"))
                    .filter(|p| p.is_file())
                    .collect();
                candidates.sort();
                if let Some(best) = candidates.pop() {
                    return Ok(best);
                }
            }
        }
    }

    for candidate in [
        r"C:\Program Files (x86)\Steam\steamapps\common\VRoid Studio\VRoidStudio.exe",
        r"C:\Program Files\VRoidStudio\VRoidStudio.exe",
    ] {
        let p = PathBuf::from(candidate);
        if p.is_file() {
            return Ok(p);
        }
    }

    bail!(
        "VRoidStudio.exe not found. VRoid Studio is not bundled with vrm-ctl — please download and install VRoid Studio from https://vroid.com/studio (or Steam), or set the VROID_STUDIO_EXE environment variable to its executable path."
    )
}

pub fn find_bridge_dll() -> Result<PathBuf> {
    if let Ok(env_dll) = std::env::var("VRM_BRIDGE_DLL") {
        let p = PathBuf::from(env_dll);
        if p.is_file() {
            return Ok(std::fs::canonicalize(&p).unwrap_or(p));
        }
    }
    let exe = std::env::current_exe()?;
    if let Some(dir) = exe.parent() {
        let candidate = dir.join("vrm_bridge.dll");
        if candidate.is_file() {
            let abs = std::fs::canonicalize(&candidate).unwrap_or(candidate);
            let clean = PathBuf::from(abs.to_string_lossy().trim_start_matches(r"\\?\"));
            return Ok(clean);
        }
    }
    bail!("vrm_bridge.dll not found next to vrm-ctl.exe (build workspace with `cargo build --release`)")
}

pub fn find_vroid_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return pids;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let nul = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..nul]);
                if name.eq_ignore_ascii_case("VRoidStudio.exe") {
                    pids.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    pids
}

fn is_module_loaded_in_pid(pid: u32, module_name_substr: &str) -> bool {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return false;
        }
        let mut me: MODULEENTRY32W = std::mem::zeroed();
        me.dwSize = std::mem::size_of::<MODULEENTRY32W>() as u32;
        let mut found = false;
        if Module32FirstW(snap, &mut me) != 0 {
            loop {
                let nul = me
                    .szModule
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(me.szModule.len());
                let mname = String::from_utf16_lossy(&me.szModule[..nul]);
                if mname
                    .to_ascii_lowercase()
                    .contains(&module_name_substr.to_ascii_lowercase())
                {
                    found = true;
                    break;
                }
                if Module32NextW(snap, &mut me) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        found
    }
}

pub fn inject_dll(pid: u32, dll_path: &Path) -> Result<()> {
    if is_module_loaded_in_pid(pid, "vrm_bridge") {
        return Ok(());
    }
    // Stage a per-PID copy under %LOCALAPPDATA%\vrm-ctl\runtime\ so target\release\vrm_bridge.dll
    // is never file-locked by a running VRoidStudio.exe during rebuilds!
    let rt_dir = vrm_protocol::session_dir().join("runtime");
    let _ = std::fs::create_dir_all(&rt_dir);
    let live_pids = find_vroid_pids();
    if let Ok(entries) = std::fs::read_dir(&rt_dir) {
        for ent in entries.flatten() {
            let fname = ent.file_name().to_string_lossy().into_owned();
            if let Some(num_s) = fname
                .strip_prefix("vrm_bridge_")
                .and_then(|s| s.strip_suffix(".dll"))
            {
                if let Ok(old_pid) = num_s.parse::<u32>() {
                    if !live_pids.contains(&old_pid) {
                        let _ = std::fs::remove_file(ent.path());
                        let _ = std::fs::remove_file(vrm_protocol::session_file_for_pid(old_pid));
                    }
                }
            }
        }
    }
    let staged_path = rt_dir.join(format!("vrm_bridge_{pid}.dll"));
    let load_target = if std::fs::copy(dll_path, &staged_path).is_ok() {
        staged_path
    } else {
        dll_path.to_path_buf()
    };

    let wide_path: Vec<u16> = load_target
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let byte_len = wide_path.len() * 2;

    unsafe {
        let hproc = OpenProcess(
            PROCESS_CREATE_THREAD
                | PROCESS_QUERY_INFORMATION
                | PROCESS_VM_OPERATION
                | PROCESS_VM_WRITE
                | PROCESS_VM_READ,
            0,
            pid,
        );
        if hproc.is_null() {
            bail!(
                "OpenProcess(pid={pid}) failed (if VRoid Studio runs as Administrator, run vrm-ctl with matching privileges)"
            );
        }

        let remote_mem = VirtualAllocEx(
            hproc,
            std::ptr::null(),
            byte_len,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        if remote_mem.is_null() {
            CloseHandle(hproc);
            bail!("VirtualAllocEx failed in target process {pid}");
        }

        let mut written = 0usize;
        let ok_write = WriteProcessMemory(
            hproc,
            remote_mem,
            wide_path.as_ptr() as *const _,
            byte_len,
            &mut written,
        );
        if ok_write == 0 || written != byte_len {
            VirtualFreeEx(hproc, remote_mem, 0, MEM_RELEASE);
            CloseHandle(hproc);
            bail!("WriteProcessMemory failed in target process {pid}");
        }

        let k32_wide: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
        let h_k32 = GetModuleHandleW(k32_wide.as_ptr());
        let load_lib_addr = GetProcAddress(h_k32, b"LoadLibraryW\0".as_ptr())
            .ok_or_else(|| anyhow!("GetProcAddress(LoadLibraryW) failed"))?;

        let start_routine: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32 =
            std::mem::transmute(load_lib_addr);
        let hthread = CreateRemoteThread(
            hproc,
            std::ptr::null(),
            0,
            Some(start_routine),
            remote_mem,
            0,
            std::ptr::null_mut(),
        );
        if hthread.is_null() {
            VirtualFreeEx(hproc, remote_mem, 0, MEM_RELEASE);
            CloseHandle(hproc);
            bail!("CreateRemoteThread(LoadLibraryW) failed for process {pid}");
        }

        WaitForSingleObject(hthread, 15_000);
        CloseHandle(hthread);
        VirtualFreeEx(hproc, remote_mem, 0, MEM_RELEASE);
        CloseHandle(hproc);
    }
    Ok(())
}

fn warn_if_protocol_mismatch(pid: u32, observed: Option<&str>) {
    match observed {
        Some(ver) if ver == PROTOCOL_VERSION => {}
        Some(ver) => {
            eprintln!(
                "Warning: VRoid Studio PID {pid} is running bridge protocol '{ver}', but vrm-ctl expects '{PROTOCOL_VERSION}'. Restart VRoid Studio to load the updated vrm_bridge.dll."
            );
        }
        None => {
            eprintln!(
                "Warning: VRoid Studio PID {pid} did not report a bridge protocol_version (expected '{PROTOCOL_VERSION}'). Restart VRoid Studio if newer features behave unexpectedly."
            );
        }
    }
}

pub fn inspect_local_environment() -> Value {
    let exe = find_vroid_exe().ok().map(|p| p.display().to_string());
    let dll = find_bridge_dll().ok().map(|p| p.display().to_string());
    let pids = find_vroid_pids();
    let sessions: Vec<Value> = pids
        .iter()
        .map(|&pid| {
            let sf = session_file_for_pid(pid);
            let info = std::fs::read(&sf)
                .ok()
                .and_then(|b| serde_json::from_slice::<BridgeSessionInfo>(&b).ok());
            match info {
                Some(s) => json!({
                    "pid": pid,
                    "port": s.port,
                    "protocol_version": s.protocol_version,
                    "protocol_compatible": s.protocol_version == PROTOCOL_VERSION,
                    "dll_path": s.dll_path,
                    "session_file": sf.display().to_string(),
                }),
                None => json!({
                    "pid": pid,
                    "attached": false,
                    "session_file": sf.display().to_string(),
                }),
            }
        })
        .collect();
    let mut report = json!({
        "cli_version": env!("CARGO_PKG_VERSION"),
        "cli_protocol_version": PROTOCOL_VERSION,
        "vroid_installed": exe.is_some(),
        "vroid_exe": exe,
        "bridge_dll": dll,
        "running_pids": pids,
        "sessions": sessions,
    });
    if report["vroid_installed"] == json!(false) {
        report["install_hint"] = json!(
            "VRoid Studio is not bundled. Download and install VRoid Studio from https://vroid.com/studio (or Steam), or set VROID_STUDIO_EXE."
        );
    }
    report
}

fn try_connect_existing(pid: u32) -> Option<BridgeClient> {
    let sess_file = session_file_for_pid(pid);
    if let Ok(bytes) = std::fs::read(&sess_file) {
        if let Ok(info) = serde_json::from_slice::<BridgeSessionInfo>(&bytes) {
            if info.pid == pid {
                if let Ok(mut client) =
                    BridgeClient::connect_to_port(pid, info.port, Duration::from_millis(400))
                {
                    if let Ok(pong) = client.call("ping", json!({})) {
                        if pong.get("pid").and_then(|v| v.as_u64()) == Some(pid as u64) {
                            let ver = pong
                                .get("protocol_version")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .or_else(|| {
                                    (!info.protocol_version.is_empty())
                                        .then(|| info.protocol_version.clone())
                                });
                            warn_if_protocol_mismatch(pid, ver.as_deref());
                            client.bridge_protocol_version = ver;
                            return Some(client);
                        }
                    }
                }
            }
        }
    }
    // Fallback port scan in case session file wasn't flushed yet
    for port in DEFAULT_BRIDGE_PORT..(DEFAULT_BRIDGE_PORT + 8) {
        if let Ok(mut client) = BridgeClient::connect_to_port(pid, port, Duration::from_millis(120))
        {
            if let Ok(pong) = client.call("ping", json!({})) {
                if pong.get("pid").and_then(|v| v.as_u64()) == Some(pid as u64) {
                    let ver = pong
                        .get("protocol_version")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    warn_if_protocol_mismatch(pid, ver.as_deref());
                    client.bridge_protocol_version = ver;
                    return Some(client);
                }
            }
        }
    }
    None
}

pub fn launch_vroid_process(exe_override: Option<&Path>) -> Result<u32> {
    let exe = match exe_override {
        Some(p) => p.to_path_buf(),
        None => find_vroid_exe()?,
    };
    let work_dir = exe
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));

    // Use CreateProcessW with bInheritHandles = 0 (FALSE) so VRoidStudio.exe never
    // inherits parent stdout/stderr pipes from MCP hosts or subprocess.run(capture_output=True)!
    let cmd_wide: Vec<u16> = format!("\"{}\"\0", exe.display()).encode_utf16().collect();
    let mut cmd_buf = cmd_wide;
    let dir_wide: Vec<u16> = format!("{}\0", work_dir.display()).encode_utf16().collect();

    unsafe {
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();

        let ok = CreateProcessW(
            std::ptr::null(),
            cmd_buf.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0, // bInheritHandles = FALSE
            CREATE_NEW_PROCESS_GROUP,
            std::ptr::null(),
            dir_wide.as_ptr(),
            &si,
            &mut pi,
        );
        if ok == 0 {
            bail!("CreateProcessW failed to launch '{}'", exe.display());
        }
        let pid = pi.dwProcessId;
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        Ok(pid)
    }
}

pub fn ensure_connected(target_pid: Option<u32>, auto_launch: bool) -> Result<BridgeClient> {
    let pid = if let Some(p) = target_pid {
        p
    } else {
        let mut pids = find_vroid_pids();
        if pids.is_empty() {
            if !auto_launch {
                bail!(
                    "VRoid Studio is not running. Start VRoid Studio or run `vrm-ctl launch` (or pass `--auto-launch`)."
                );
            }
            launch_vroid_process(None)?
        } else {
            pids.remove(0)
        }
    };

    if let Some(client) = try_connect_existing(pid) {
        return Ok(client);
    }

    // Wait until GameAssembly.dll is loaded in target process before injecting
    let wait_ga_deadline = Instant::now() + Duration::from_secs(45);
    while !is_module_loaded_in_pid(pid, "GameAssembly.dll") {
        if Instant::now() >= wait_ga_deadline {
            bail!(
                "Timed out waiting for VRoidStudio.exe (pid={pid}) to load GameAssembly.dll{}",
                bridge_timeout_detail(pid)
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let dll_path = find_bridge_dll()?;
    inject_dll(pid, &dll_path)?;

    let connect_deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(client) = try_connect_existing(pid) {
            // Also wait until MainViewModel is ready if newly launched
            let ready_deadline = Instant::now() + Duration::from_secs(45);
            let mut client = client;
            loop {
                if let Ok(st) = client.call("status", json!({})) {
                    let reason = st.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                    if !reason.starts_with("NOT_READY:") {
                        return Ok(client);
                    }
                }
                if Instant::now() >= ready_deadline {
                    return Ok(client);
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        if Instant::now() >= connect_deadline {
            bail!(
                "Injected vrm_bridge.dll into pid {pid}, but bridge did not come online within 60s{}",
                bridge_timeout_detail(pid)
            );
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_error_log_path_matches_bridge_worker_contract() {
        assert_eq!(
            bridge_error_log_path(42)
                .file_name()
                .and_then(|s| s.to_str()),
            Some("bridge-error-42.log")
        );
    }

    #[test]
    fn tail_text_keeps_only_the_requested_suffix() {
        assert_eq!(tail_text("0123456789", 4), "6789");
        assert_eq!(tail_text("short", 32), "short");
    }

    #[test]
    fn enrich_quit_result_adds_verified_exit_metadata() {
        let mut result = json!({ "quitting": true });
        enrich_quit_result(&mut result, 42, false, true);
        assert_eq!(result["pid"], 42);
        assert_eq!(result["exited"], true);
        assert_eq!(result["terminated_by_fallback"], false);
    }
}
