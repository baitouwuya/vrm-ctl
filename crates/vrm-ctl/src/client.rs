use crate::platform;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use vrm_protocol::{
    session_dir, session_file_for_pid, BridgeSessionInfo, RpcRequest, RpcResponse,
    DEFAULT_BRIDGE_PORT, PROTOCOL_VERSION,
};

pub use crate::platform::{find_bridge_dll, find_vroid_exe, find_vroid_pids, launch_vroid_process};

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

                platform::terminate_pid_and_wait(pid)?;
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
                let was_running = platform::is_vroid_pid_running(pid);
                if was_running {
                    platform::terminate_pid_and_wait(pid)?;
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

fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while platform::is_vroid_pid_running(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

fn remove_stale_session_file(pid: u32) {
    if !platform::is_vroid_pid_running(pid) {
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

fn warn_if_protocol_mismatch(pid: u32, observed: Option<&str>) {
    let lib = platform::bridge_artifact_name();
    match observed {
        Some(ver) if ver == PROTOCOL_VERSION => {}
        Some(ver) => {
            eprintln!(
                "Warning: VRoid Studio PID {pid} is running bridge protocol '{ver}', but vrm-ctl expects '{PROTOCOL_VERSION}'. Restart VRoid Studio to load the updated {lib}."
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
                Some(s) => {
                    let mut entry = json!({
                        "pid": pid,
                        "attached": true,
                        "port": s.port,
                        "protocol_version": s.protocol_version,
                        "protocol_compatible": s.protocol_version == PROTOCOL_VERSION,
                        "dll_path": s.dll_path,
                        "session_file": sf.display().to_string(),
                    });
                    #[cfg(target_os = "macos")]
                    if let Some(obj) = entry.as_object_mut() {
                        obj.insert("staged".into(), json!(platform::is_pid_staged(pid)));
                    }
                    entry
                }
                None => {
                    let mut entry = json!({
                        "pid": pid,
                        "attached": false,
                        "session_file": sf.display().to_string(),
                    });
                    platform::enrich_unattached_session(pid, &mut entry);
                    entry
                }
            }
        })
        .collect();
    let mut report = json!({
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cli_version": env!("CARGO_PKG_VERSION"),
        "cli_protocol_version": PROTOCOL_VERSION,
        "vroid_installed": exe.is_some(),
        "vroid_exe": exe,
        "bridge_dll": dll,
        "running_pids": pids,
        "sessions": sessions,
    });
    platform::enrich_local_environment(&mut report);
    if report["vroid_installed"] == json!(false) {
        report["install_hint"] = json!(platform::install_hint());
    }
    report
}

pub fn try_connect_existing(pid: u32) -> Option<BridgeClient> {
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
    for port in DEFAULT_BRIDGE_PORT..(DEFAULT_BRIDGE_PORT + 32) {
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

fn wait_until_bridge_ready(mut client: BridgeClient) -> BridgeClient {
    let ready_deadline = Instant::now() + Duration::from_secs(45);
    loop {
        if let Ok(st) = client.call("status", json!({})) {
            let reason = st.get("reason").and_then(|v| v.as_str()).unwrap_or("");
            if !reason.starts_with("NOT_READY:") {
                return client;
            }
        }
        if Instant::now() >= ready_deadline {
            return client;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// On macOS, inspect if VRoid Studio is running ONLY as unmodified signed instance(s) without a bridge.
#[cfg(target_os = "macos")]
pub fn unbridged_running_status_report(pids: &[u32]) -> Option<Value> {
    if pids.is_empty() {
        return None;
    }
    if pids
        .iter()
        .any(|&pid| platform::is_pid_staged(pid) || try_connect_existing(pid).is_some())
    {
        return None;
    }
    let exe = find_vroid_exe().ok().map(|p| p.display().to_string());
    Some(json!({
        "running": true,
        "attached": false,
        "connected": false,
        "unbridged_pids": pids,
        "vroid_exe": exe,
        "platform": std::env::consts::OS,
        "cli_version": env!("CARGO_PKG_VERSION"),
        "cli_protocol_version": PROTOCOL_VERSION,
        "reason": "UNBRIDGED_VROID_RUNNING",
        "hint": "VRoid Studio is running without the vrm-ctl bridge (launched outside vrm-ctl; macOS Hardened Runtime/Sandbox prevents attaching to an already-running signed app). Quit it and run `vrm-ctl launch`, or run `vrm-ctl launch --new-instance`."
    }))
}

#[cfg(not(target_os = "macos"))]
pub fn unbridged_running_status_report(_pids: &[u32]) -> Option<Value> {
    None
}

#[cfg(windows)]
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
    while !platform::is_module_loaded_in_pid(pid, "GameAssembly.dll") {
        if Instant::now() >= wait_ga_deadline {
            bail!(
                "Timed out waiting for VRoidStudio.exe (pid={pid}) to load GameAssembly.dll{}",
                bridge_timeout_detail(pid)
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let dll_path = find_bridge_dll()?;
    platform::inject_dll(pid, &dll_path)?;

    let connect_deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(client) = try_connect_existing(pid) {
            return Ok(wait_until_bridge_ready(client));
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

#[cfg(target_os = "macos")]
pub fn ensure_connected(target_pid: Option<u32>, auto_launch: bool) -> Result<BridgeClient> {
    let pid = if let Some(p) = target_pid {
        if let Some(client) = try_connect_existing(p) {
            return Ok(client);
        }
        if !platform::is_vroid_pid_running(p) {
            bail!("VRoid Studio process pid={p} is not running");
        }
        if !platform::is_pid_staged(p) {
            return Err(platform::unbridged_vroid_error(&[p]));
        }
        p
    } else {
        let pids = find_vroid_pids();
        if pids.is_empty() {
            if !auto_launch {
                bail!(
                    "VRoid Studio is not running. Start it with `vrm-ctl launch` (or pass `--auto-launch`)."
                );
            }
            launch_vroid_process(None)?
        } else {
            // 1. Prefer any PID that already has a live bridge (staged PIDs are sorted first)
            for &p in &pids {
                if let Some(client) = try_connect_existing(p) {
                    return Ok(client);
                }
            }
            // 2. Otherwise prefer a staged PID still booting up
            if let Some(&staged_pid) = pids.iter().find(|&&p| platform::is_pid_staged(p)) {
                staged_pid
            } else {
                // 3. Only unmodified signed VRoid Studio instance(s) running -> fail fast
                return Err(platform::unbridged_vroid_error(&pids));
            }
        }
    };

    let connect_deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(client) = try_connect_existing(pid) {
            return Ok(wait_until_bridge_ready(client));
        }
        if !platform::is_vroid_pid_running(pid) {
            bail!(
                "VRoid Studio (pid={pid}) exited before libvrm_bridge.dylib came online{}",
                bridge_timeout_detail(pid)
            );
        }
        if Instant::now() >= connect_deadline {
            bail!(
                "Launched VRoid Studio (pid={pid}) with DYLD_INSERT_LIBRARIES, but libvrm_bridge.dylib did not come online within 60s{}",
                bridge_timeout_detail(pid)
            );
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn ensure_connected(_target_pid: Option<u32>, _auto_launch: bool) -> Result<BridgeClient> {
    bail!("Unsupported OS: vrm-ctl currently supports Windows and macOS")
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
