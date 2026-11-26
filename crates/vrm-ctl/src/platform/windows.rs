use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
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

pub fn bridge_artifact_name() -> &'static str {
    "vrm_bridge.dll"
}

pub fn install_hint() -> &'static str {
    "VRoid Studio is not bundled. Download and install VRoid Studio from https://vroid.com/studio (or Steam), or set VROID_STUDIO_EXE."
}

pub fn is_vroid_pid_running(pid: u32) -> bool {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        CloseHandle(handle);
        true
    }
}

pub fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while is_vroid_pid_running(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

pub fn terminate_pid_and_wait(pid: u32) -> Result<()> {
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

pub fn is_module_loaded_in_pid(pid: u32, module_name_substr: &str) -> bool {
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

pub fn offline_vroid_data_dirs() -> Result<Vec<PathBuf>> {
    let user_profile = std::env::var("USERPROFILE")
        .map_err(|_| anyhow!("USERPROFILE environment variable not set"))?;
    Ok(vec![Path::new(&user_profile)
        .join("AppData")
        .join("LocalLow")
        .join("pixiv")
        .join("VRoid Studio")])
}

pub fn enrich_local_environment(_report: &mut Value) {}

pub fn enrich_unattached_session(_pid: u32, _entry: &mut Value) {}
