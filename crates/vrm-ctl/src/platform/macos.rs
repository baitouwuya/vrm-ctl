use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::ffi::{c_void, CStr};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vrm_protocol::{session_dir, session_file_for_pid, BridgeSessionInfo};

const PROC_PIDPATHINFO_MAXSIZE: u32 = 4096;
const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;
const ESRCH: i32 = 3;
const EPERM: i32 = 1;

static DYLIB_STAGE_COUNTER: AtomicU64 = AtomicU64::new(1);

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn proc_listallpids(buffer: *mut c_void, buffersize: i32) -> i32;
    fn proc_pidpath(pid: i32, buffer: *mut c_void, buffersize: u32) -> i32;
    fn __error() -> *mut i32;
}

fn last_errno() -> i32 {
    unsafe { *__error() }
}

pub fn bridge_artifact_name() -> &'static str {
    "libvrm_bridge.dylib"
}

pub fn install_hint() -> &'static str {
    "VRoid Studio is not bundled. Install VRoid Studio from https://vroid.com/studio (or Steam), or set VROID_STUDIO_APP (or VROID_STUDIO_EXE) to VRoidStudio.app."
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct StagedAppMeta {
    source_app: String,
    bundle_short_version: String,
    bundle_version: String,
    unity_build_number: String,
    executable_name: String,
    executable_size: u64,
    executable_mtime_secs: u64,
}

fn runtime_dir() -> PathBuf {
    session_dir().join("runtime")
}

pub fn staged_app_path() -> PathBuf {
    runtime_dir().join("VRoidStudio.app")
}

fn staged_meta_path() -> PathBuf {
    runtime_dir().join("staged_meta.json")
}

fn pid_exists(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    let rc = unsafe { kill(pid as i32, 0) };
    if rc == 0 {
        true
    } else {
        last_errno() == EPERM
    }
}

pub fn pid_executable_path(pid: u32) -> Option<PathBuf> {
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    let mut buf = vec![0u8; PROC_PIDPATHINFO_MAXSIZE as usize];
    let len = unsafe {
        proc_pidpath(
            pid as i32,
            buf.as_mut_ptr() as *mut c_void,
            PROC_PIDPATHINFO_MAXSIZE,
        )
    };
    if len <= 0 {
        return None;
    }
    let cstr = CStr::from_bytes_until_nul(&buf).ok()?;
    let s = cstr.to_str().ok()?;
    if s.is_empty() {
        None
    } else {
        Some(PathBuf::from(s))
    }
}

pub fn is_vroid_process_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let name_matches =
        name.eq_ignore_ascii_case("VRoid Studio") || name.eq_ignore_ascii_case("VRoidStudio");
    if !name_matches {
        return false;
    }
    let s = path.to_string_lossy();
    s.contains("/Contents/MacOS/")
}

pub fn is_staged_vroid_path(path: &Path) -> bool {
    let staged_root = staged_app_path();
    let canon_staged = std::fs::canonicalize(&staged_root).unwrap_or(staged_root);
    let canon_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canon_path.starts_with(&canon_staged)
}

pub fn is_pid_staged(pid: u32) -> bool {
    pid_executable_path(pid)
        .map(|p| is_staged_vroid_path(&p))
        .unwrap_or(false)
}

pub fn is_vroid_pid_running(pid: u32) -> bool {
    if !pid_exists(pid) {
        return false;
    }
    match pid_executable_path(pid) {
        Some(path) => is_vroid_process_path(&path),
        None => false,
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
    if !is_vroid_pid_running(pid) {
        return Ok(());
    }
    let rc_term = unsafe { kill(pid as i32, SIGTERM) };
    if rc_term != 0 {
        let err = last_errno();
        if err == ESRCH {
            return Ok(());
        }
        bail!("PROCESS_TERMINATE_FAILED: kill(pid={pid}, SIGTERM) failed (errno={err})");
    }

    if wait_for_pid_exit(pid, Duration::from_millis(1500)) {
        return Ok(());
    }

    if !is_vroid_pid_running(pid) {
        return Ok(());
    }

    let rc_kill = unsafe { kill(pid as i32, SIGKILL) };
    if rc_kill != 0 {
        let err = last_errno();
        if err == ESRCH {
            return Ok(());
        }
        bail!("PROCESS_TERMINATE_FAILED: kill(pid={pid}, SIGKILL) failed (errno={err})");
    }

    if !wait_for_pid_exit(pid, Duration::from_secs(5)) {
        bail!("PROCESS_TERMINATE_TIMEOUT: VRoid Studio pid={pid} remained alive after SIGTERM/SIGKILL");
    }
    Ok(())
}

pub fn find_vroid_pids() -> Vec<u32> {
    let estimated = unsafe { proc_listallpids(std::ptr::null_mut(), 0) };
    if estimated <= 0 {
        return Vec::new();
    }
    let cap = (estimated as usize).saturating_add(128);
    let mut pids = vec![0i32; cap];
    let buf_bytes = (pids.len() * std::mem::size_of::<i32>()) as i32;
    let count = unsafe { proc_listallpids(pids.as_mut_ptr() as *mut c_void, buf_bytes) };
    if count <= 0 {
        return Vec::new();
    }
    let used = (count as usize).min(pids.len());
    let mut result = Vec::new();
    for &raw_pid in &pids[..used] {
        if raw_pid <= 0 {
            continue;
        }
        let pid = raw_pid as u32;
        if let Some(path) = pid_executable_path(pid) {
            if is_vroid_process_path(&path) {
                result.push(pid);
            }
        }
    }
    // Prefer staged (bridged) PIDs first for deterministic ordering
    result.sort_by_key(|&pid| (!is_pid_staged(pid), pid));
    result
}

fn read_plist_string_xml(xml: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let idx = xml.find(&needle)?;
    let rest = &xml[idx + needle.len()..];
    let start_tag = "<string>";
    let s_idx = rest.find(start_tag)?;
    let after_start = &rest[s_idx + start_tag.len()..];
    let e_idx = after_start.find("</string>")?;
    Some(after_start[..e_idx].trim().to_string())
}

fn read_info_plist_fields(app_bundle: &Path) -> (String, String, String, String) {
    let plist_path = app_bundle.join("Contents").join("Info.plist");
    if let Ok(xml) = std::fs::read_to_string(&plist_path) {
        if xml.contains("<plist") {
            let exe = read_plist_string_xml(&xml, "CFBundleExecutable")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "VRoid Studio".to_string());
            let short_ver = read_plist_string_xml(&xml, "CFBundleShortVersionString")
                .unwrap_or_default();
            let ver = read_plist_string_xml(&xml, "CFBundleVersion").unwrap_or_default();
            let unity = read_plist_string_xml(&xml, "UnityBuildNumber").unwrap_or_default();
            return (exe, short_ver, ver, unity);
        }
    }
    // Fallback for binary plists via macOS plutil
    if let Ok(out) = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(&plist_path)
        .output()
    {
        if out.status.success() {
            if let Ok(val) = serde_json::from_slice::<Value>(&out.stdout) {
                let get_s = |k: &str| {
                    val.get(k)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                };
                let exe = {
                    let s = get_s("CFBundleExecutable");
                    if s.is_empty() {
                        "VRoid Studio".to_string()
                    } else {
                        s
                    }
                };
                return (
                    exe,
                    get_s("CFBundleShortVersionString"),
                    get_s("CFBundleVersion"),
                    get_s("UnityBuildNumber"),
                );
            }
        }
    }
    (
        "VRoid Studio".to_string(),
        String::new(),
        String::new(),
        String::new(),
    )
}

pub fn resolve_vroid_app_and_exe(input: &Path) -> Option<(PathBuf, PathBuf)> {
    if input.is_dir() {
        let is_app = input
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("app"))
            .unwrap_or(false);
        if is_app {
            let (exe_name, _, _, _) = read_info_plist_fields(input);
            let macos_dir = input.join("Contents").join("MacOS");
            for candidate_name in [exe_name.as_str(), "VRoid Studio", "VRoidStudio"] {
                let exe = macos_dir.join(candidate_name);
                if exe.is_file() {
                    let app_canon = std::fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
                    let exe_canon = std::fs::canonicalize(&exe).unwrap_or(exe);
                    return Some((app_canon, exe_canon));
                }
            }
        }
    } else if input.is_file() {
        // Walk up <App.app>/Contents/MacOS/<exe>
        if let Some(macos_dir) = input.parent() {
            if macos_dir.file_name().and_then(|s| s.to_str()) == Some("MacOS") {
                if let Some(contents_dir) = macos_dir.parent() {
                    if contents_dir.file_name().and_then(|s| s.to_str()) == Some("Contents") {
                        if let Some(app_dir) = contents_dir.parent() {
                            if app_dir.is_dir() {
                                let app_canon = std::fs::canonicalize(app_dir)
                                    .unwrap_or_else(|_| app_dir.to_path_buf());
                                let exe_canon = std::fs::canonicalize(input)
                                    .unwrap_or_else(|_| input.to_path_buf());
                                return Some((app_canon, exe_canon));
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn find_vroid_app_and_exe() -> Result<(PathBuf, PathBuf)> {
    for var in ["VROID_STUDIO_APP", "VROID_STUDIO_EXE"] {
        if let Ok(raw) = std::env::var(var) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                if let Some(found) = resolve_vroid_app_and_exe(Path::new(trimmed)) {
                    return Ok(found);
                }
            }
        }
    }

    let mut candidates = vec![
        PathBuf::from("/Applications/VRoidStudio.app"),
        PathBuf::from("/Applications/VRoid Studio.app"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(home);
        candidates.push(h.join("Applications").join("VRoidStudio.app"));
        candidates.push(h.join("Applications").join("VRoid Studio.app"));
        let steam = h
            .join("Library")
            .join("Application Support")
            .join("Steam")
            .join("steamapps")
            .join("common")
            .join("VRoid Studio");
        candidates.push(steam.join("VRoidStudio.app"));
        candidates.push(steam.join("VRoid Studio.app"));
    }

    for candidate in candidates {
        if let Some(found) = resolve_vroid_app_and_exe(&candidate) {
            return Ok(found);
        }
    }

    bail!(
        "VRoidStudio.app not found. VRoid Studio is not bundled with vrm-ctl — please download and install VRoid Studio from https://vroid.com/studio (or Steam), or set VROID_STUDIO_APP (or VROID_STUDIO_EXE) to its .app bundle or executable path."
    )
}

pub fn find_vroid_exe() -> Result<PathBuf> {
    find_vroid_app_and_exe().map(|(_, exe)| exe)
}

pub fn find_bridge_dll() -> Result<PathBuf> {
    for var in ["VRM_BRIDGE_DYLIB", "VRM_BRIDGE_DLL"] {
        if let Ok(env_lib) = std::env::var(var) {
            let trimmed = env_lib.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_file() {
                    return Ok(std::fs::canonicalize(&p).unwrap_or(p));
                }
            }
        }
    }

    let exe = std::env::current_exe()?;
    if let Some(dir) = exe.parent() {
        let candidate = dir.join("libvrm_bridge.dylib");
        if candidate.is_file() {
            return Ok(std::fs::canonicalize(&candidate).unwrap_or(candidate));
        }
    }

    bail!(
        "libvrm_bridge.dylib not found next to vrm-ctl (build workspace with `cargo build --release`, or set VRM_BRIDGE_DYLIB)"
    )
}

fn compute_staged_meta(source_app: &Path, source_exe: &Path) -> Result<StagedAppMeta> {
    let (exe_name, short_ver, ver, unity) = read_info_plist_fields(source_app);
    let md = std::fs::metadata(source_exe)
        .with_context(|| format!("Failed to stat '{}'", source_exe.display()))?;
    let mtime_secs = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let canonical_app =
        std::fs::canonicalize(source_app).unwrap_or_else(|_| source_app.to_path_buf());
    Ok(StagedAppMeta {
        source_app: canonical_app.display().to_string(),
        bundle_short_version: short_ver,
        bundle_version: ver,
        unity_build_number: unity,
        executable_name: exe_name,
        executable_size: md.len(),
        executable_mtime_secs: mtime_secs,
    })
}

fn is_staged_cache_valid(expected: &StagedAppMeta) -> Option<(PathBuf, PathBuf)> {
    let staged_app = staged_app_path();
    let meta_bytes = std::fs::read(staged_meta_path()).ok()?;
    let cached: StagedAppMeta = serde_json::from_slice(&meta_bytes).ok()?;
    if &cached != expected {
        return None;
    }
    let staged_exe = staged_app
        .join("Contents")
        .join("MacOS")
        .join(&cached.executable_name);
    if !staged_exe.is_file() {
        return None;
    }
    Some((staged_app, staged_exe))
}

fn run_cmd_checked(program: &str, args: &[&std::ffi::OsStr], desc: &str) -> Result<()> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("Failed to invoke `{program}` for {desc}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        bail!("{desc} failed (`{program}` exited with {}): {detail}", out.status);
    }
    Ok(())
}

/// Clone original `VRoidStudio.app` into `<session_dir>/runtime/VRoidStudio.app` via APFS CoW
/// (`cp -cR`, fallback `cp -R`) without modifying the user's original installation, strip
/// quarantine, and ad-hoc sign non-deep so `DYLD_INSERT_LIBRARIES` is permitted while keeping
/// `GameAssembly.dylib` (255 MB) and `data.unity3d` (1 GB) CoW-shared.
pub fn ensure_staged_app(exe_override: Option<&Path>) -> Result<(PathBuf, PathBuf)> {
    let (source_app, source_exe) = match exe_override {
        Some(p) => resolve_vroid_app_and_exe(p).ok_or_else(|| {
            anyhow!(
                "Could not resolve a macOS .app bundle from '{}'",
                p.display()
            )
        })?,
        None => find_vroid_app_and_exe()?,
    };

    let expected_meta = compute_staged_meta(&source_app, &source_exe)?;
    if let Some(cached) = is_staged_cache_valid(&expected_meta) {
        return Ok(cached);
    }

    let rt_dir = runtime_dir();
    std::fs::create_dir_all(&rt_dir)
        .with_context(|| format!("Failed to create staging dir '{}'", rt_dir.display()))?;

    let my_pid = std::process::id();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let tmp_app = rt_dir.join(format!("VRoidStudio.app.tmp.{my_pid}.{stamp}"));
    if tmp_app.exists() {
        let _ = std::fs::remove_dir_all(&tmp_app);
    }

    // 1. APFS CoW clone into temp sibling (never cp -cR onto an existing .app)
    let cow_ok = Command::new("/bin/cp")
        .arg("-cR")
        .arg(&source_app)
        .arg(&tmp_app)
        .stdin(Stdio::null())
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !cow_ok {
        if tmp_app.exists() {
            let _ = std::fs::remove_dir_all(&tmp_app);
        }
        run_cmd_checked(
            "/bin/cp",
            &[
                std::ffi::OsStr::new("-R"),
                source_app.as_os_str(),
                tmp_app.as_os_str(),
            ],
            "staging copy of VRoidStudio.app",
        )?;
    }

    // 2. Best-effort quarantine strip
    let _ = Command::new("/usr/bin/xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(&tmp_app)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    // Ensure main executable and _CodeSignature are owner-writable before ad-hoc signing
    // (handles read-only app bundles copied from DMGs without touching Frameworks/Resources).
    let ensure_owner_writable = |p: &Path| {
        if let Ok(md) = std::fs::metadata(p) {
            let mut perms = md.permissions();
            let mode = perms.mode();
            if (mode & 0o200) == 0 {
                perms.set_mode(mode | 0o200);
                let _ = std::fs::set_permissions(p, perms);
            }
        }
    };
    let contents_dir = tmp_app.join("Contents");
    ensure_owner_writable(&contents_dir);
    ensure_owner_writable(&contents_dir.join("MacOS"));
    ensure_owner_writable(
        &contents_dir
            .join("MacOS")
            .join(&expected_meta.executable_name),
    );
    let sig_dir = contents_dir.join("_CodeSignature");
    ensure_owner_writable(&sig_dir);
    ensure_owner_writable(&sig_dir.join("CodeResources"));

    // 3. Non-deep ad-hoc codesign removes Hardened Runtime & App Sandbox while preserving CoW on Frameworks/Resources
    if let Err(err) = run_cmd_checked(
        "/usr/bin/codesign",
        &[
            std::ffi::OsStr::new("--force"),
            std::ffi::OsStr::new("--sign"),
            std::ffi::OsStr::new("-"),
            tmp_app.as_os_str(),
        ],
        "ad-hoc signing staged VRoidStudio.app",
    ) {
        let _ = std::fs::remove_dir_all(&tmp_app);
        return Err(err);
    }

    // 4. Atomic swap into <runtime>/VRoidStudio.app
    let final_app = staged_app_path();
    let old_app = rt_dir.join(format!("VRoidStudio.app.old.{my_pid}.{stamp}"));
    let had_existing = final_app.exists();
    if had_existing {
        if std::fs::rename(&final_app, &old_app).is_err() {
            let _ = std::fs::remove_dir_all(&final_app);
        }
    }
    if let Err(e) = std::fs::rename(&tmp_app, &final_app) {
        if had_existing && old_app.exists() && !final_app.exists() {
            let _ = std::fs::rename(&old_app, &final_app);
        }
        let _ = std::fs::remove_dir_all(&tmp_app);
        return Err(e).with_context(|| {
            format!(
                "Failed to move staged bundle into '{}'",
                final_app.display()
            )
        });
    }
    if old_app.exists() {
        let _ = std::fs::remove_dir_all(&old_app);
    }

    // 5. Write staged_meta.json LAST (via atomic temp+rename) so incomplete staging is never treated as cached
    let meta_tmp = rt_dir.join(format!("staged_meta.json.tmp.{my_pid}.{stamp}"));
    let meta_json = serde_json::to_vec_pretty(&expected_meta)?;
    std::fs::write(&meta_tmp, &meta_json)?;
    std::fs::rename(&meta_tmp, staged_meta_path())?;

    let staged_exe = final_app
        .join("Contents")
        .join("MacOS")
        .join(&expected_meta.executable_name);
    if !staged_exe.is_file() {
        bail!(
            "Staged VRoidStudio.app is missing executable '{}'",
            staged_exe.display()
        );
    }
    Ok((final_app, staged_exe))
}

fn prune_stale_staged_dylibs(rt_dir: &Path) {
    let live_pids = find_vroid_pids();
    let mut active_paths: HashSet<PathBuf> = HashSet::new();
    for &pid in &live_pids {
        let sf = session_file_for_pid(pid);
        if let Ok(bytes) = std::fs::read(&sf) {
            if let Ok(info) = serde_json::from_slice::<BridgeSessionInfo>(&bytes) {
                let p = PathBuf::from(&info.dll_path);
                active_paths.insert(std::fs::canonicalize(&p).unwrap_or(p));
            }
        }
    }

    let now = SystemTime::now();
    if let Ok(entries) = std::fs::read_dir(rt_dir) {
        for ent in entries.flatten() {
            let fname = ent.file_name().to_string_lossy().into_owned();
            if !(fname.starts_with("libvrm_bridge_") && fname.ends_with(".dylib")) {
                continue;
            }
            let path = ent.path();
            let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if active_paths.contains(&canon) {
                continue;
            }
            // Keep recently created dylibs (<120s old) in case another instance is still launching
            let is_old = ent
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|mt| now.duration_since(mt).ok())
                .map(|age| age > Duration::from_secs(120))
                .unwrap_or(false);
            if is_old {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

fn stage_bridge_dylib(dylib_path: &Path) -> Result<PathBuf> {
    let rt_dir = runtime_dir();
    std::fs::create_dir_all(&rt_dir)?;
    prune_stale_staged_dylibs(&rt_dir);

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = DYLIB_STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let staged = rt_dir.join(format!(
        "libvrm_bridge_{stamp}_{}_{seq}.dylib",
        std::process::id()
    ));

    std::fs::copy(dylib_path, &staged).with_context(|| {
        format!(
            "Failed to stage '{}' to '{}'",
            dylib_path.display(),
            staged.display()
        )
    })?;

    run_cmd_checked(
        "/usr/bin/codesign",
        &[
            std::ffi::OsStr::new("--force"),
            std::ffi::OsStr::new("--sign"),
            std::ffi::OsStr::new("-"),
            staged.as_os_str(),
        ],
        "ad-hoc signing staged libvrm_bridge.dylib",
    )?;

    Ok(std::fs::canonicalize(&staged).unwrap_or(staged))
}

pub fn launch_vroid_process(exe_override: Option<&Path>) -> Result<u32> {
    let (_staged_app, staged_exe) = ensure_staged_app(exe_override)?;
    let bridge_src = find_bridge_dll()?;
    let staged_dylib = stage_bridge_dylib(&bridge_src)?;
    let work_dir = staged_exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let mut cmd = Command::new(&staged_exe);
    cmd.current_dir(&work_dir)
        .env("DYLD_INSERT_LIBRARIES", &staged_dylib)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "Failed to launch staged VRoid Studio at '{}'",
            staged_exe.display()
        )
    })?;
    let pid = child.id();

    // Reap child asynchronously so long-lived callers (`vrm-ctl mcp`, `vrm-ctl spec --quit-after`)
    // never leave a zombie process after `quit`, while short-lived CLI commands exit cleanly.
    std::thread::spawn(move || {
        let _ = child.wait();
    });

    Ok(pid)
}

pub fn offline_vroid_data_dirs() -> Result<Vec<PathBuf>> {
    let home = std::env::var("HOME").map_err(|_| anyhow!("HOME environment variable not set"))?;
    let h = PathBuf::from(home);
    let app_support = h.join("Library").join("Application Support");
    let container_support = h
        .join("Library")
        .join("Containers")
        .join("net.pixiv.vroid.macosx")
        .join("Data")
        .join("Library")
        .join("Application Support");
    Ok(vec![
        app_support.join("net.pixiv.vroid.macosx"),
        app_support.join("pixiv").join("VRoid Studio"),
        container_support.join("net.pixiv.vroid.macosx"),
        container_support.join("pixiv").join("VRoid Studio"),
    ])
}

pub fn enrich_local_environment(report: &mut Value) {
    let staged_app = staged_app_path();
    let app_info = find_vroid_app_and_exe().ok();
    let staged_ready = app_info
        .as_ref()
        .and_then(|(app, exe)| compute_staged_meta(app, exe).ok())
        .and_then(|meta| is_staged_cache_valid(&meta))
        .is_some();

    if let Some(obj) = report.as_object_mut() {
        obj.insert(
            "vroid_app".into(),
            json!(app_info.as_ref().map(|(a, _)| a.display().to_string())),
        );
        obj.insert(
            "bridge_dylib".into(),
            obj.get("bridge_dll").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "staged_app".into(),
            json!({
                "path": staged_app.display().to_string(),
                "cached": staged_ready,
            }),
        );
        obj.insert(
            "session_dir".into(),
            json!(session_dir().display().to_string()),
        );
    }
}

pub fn enrich_unattached_session(pid: u32, entry: &mut Value) {
    let exe_path = pid_executable_path(pid);
    let staged = exe_path
        .as_deref()
        .map(is_staged_vroid_path)
        .unwrap_or(false);
    if let Some(obj) = entry.as_object_mut() {
        obj.insert("staged".into(), json!(staged));
        if let Some(p) = exe_path {
            obj.insert("executable_path".into(), json!(p.display().to_string()));
        }
        if !staged {
            obj.insert("reason".into(), json!("launched_without_bridge"));
            obj.insert(
                "hint".into(),
                json!("This VRoid Studio process was launched outside vrm-ctl (macOS Hardened Runtime/Sandbox prevents attaching to an already-running signed app). Quit it and run `vrm-ctl launch`, or run `vrm-ctl launch --new-instance`."),
            );
        }
    }
}

pub fn unbridged_vroid_error(pids: &[u32]) -> anyhow::Error {
    let desc: Vec<String> = pids
        .iter()
        .map(|&p| match pid_executable_path(p) {
            Some(ep) => format!("pid={p} ({})", ep.display()),
            None => format!("pid={p}"),
        })
        .collect();
    anyhow!(
        "UNBRIDGED_VROID_RUNNING: VRoid Studio is running without the vrm-ctl bridge [{}]. On macOS, Hardened Runtime and App Sandbox prevent attaching to an already-running signed VRoidStudio.app. Quit VRoid Studio and run `vrm-ctl launch`, or run `vrm-ctl launch --new-instance` to start a bridged instance.",
        desc.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_xml_parser_extracts_standard_keys() {
        let sample = r#"<?xml version="1.0" encoding="utf-8"?>
<plist version="1.0">
  <dict>
    <key>CFBundleExecutable</key>
    <string>VRoid Studio</string>
    <key>CFBundleShortVersionString</key>
    <string>2.17.0</string>
    <key>CFBundleVersion</key>
    <string>0</string>
    <key>UnityBuildNumber</key>
    <string>f99f05b3e950</string>
  </dict>
</plist>"#;
        assert_eq!(
            read_plist_string_xml(sample, "CFBundleExecutable").as_deref(),
            Some("VRoid Studio")
        );
        assert_eq!(
            read_plist_string_xml(sample, "CFBundleShortVersionString").as_deref(),
            Some("2.17.0")
        );
        assert_eq!(
            read_plist_string_xml(sample, "UnityBuildNumber").as_deref(),
            Some("f99f05b3e950")
        );
        assert_eq!(read_plist_string_xml(sample, "MissingKey"), None);
    }

    #[test]
    fn vroid_process_path_matching_is_precise() {
        assert!(is_vroid_process_path(Path::new(
            "/Applications/VRoidStudio.app/Contents/MacOS/VRoid Studio"
        )));
        assert!(is_vroid_process_path(Path::new(
            "/Users/test/Library/Application Support/vrm-ctl/runtime/VRoidStudio.app/Contents/MacOS/VRoid Studio"
        )));
        assert!(!is_vroid_process_path(Path::new("/usr/local/bin/vrm-ctl")));
        assert!(!is_vroid_process_path(Path::new(
            "/tmp/VRoid Studio"
        )));
    }

    #[test]
    fn offline_vroid_data_dirs_includes_unsandboxed_and_container_paths() {
        let dirs = offline_vroid_data_dirs().unwrap();
        assert_eq!(dirs.len(), 4);
        assert!(dirs
            .iter()
            .any(|d| d.ends_with("Library/Application Support/net.pixiv.vroid.macosx")));
        assert!(dirs
            .iter()
            .any(|d| d.ends_with("Library/Application Support/pixiv/VRoid Studio")));
        assert!(dirs
            .iter()
            .any(|d| d.to_string_lossy().contains("Library/Containers/net.pixiv.vroid.macosx")));
    }

    #[test]
    fn resolve_vroid_app_and_exe_handles_bundle_and_binary_paths() {
        let base = std::env::temp_dir().join(format!("vrm-ctl-app-test-{}", std::process::id()));
        let app = base.join("VRoidStudio.app");
        let macos = app.join("Contents").join("MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::write(
            app.join("Contents").join("Info.plist"),
            r#"<plist><dict><key>CFBundleExecutable</key><string>VRoid Studio</string></dict></plist>"#,
        )
        .unwrap();
        let exe = macos.join("VRoid Studio");
        std::fs::write(&exe, b"stub").unwrap();

        let (a1, e1) = resolve_vroid_app_and_exe(&app).expect("resolve .app");
        let (a2, e2) = resolve_vroid_app_and_exe(&exe).expect("resolve binary");
        assert_eq!(a1, a2);
        assert_eq!(e1, e2);

        let _ = std::fs::remove_dir_all(&base);
    }
}
