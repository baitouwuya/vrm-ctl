#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(any(windows, target_os = "macos")))]
mod unsupported {
    use anyhow::{bail, Result};
    use serde_json::Value;
    use std::path::{Path, PathBuf};

    pub fn is_vroid_pid_running(_pid: u32) -> bool {
        false
    }

    pub fn terminate_pid_and_wait(_pid: u32) -> Result<()> {
        bail!("Unsupported OS: vrm-ctl currently supports Windows and macOS")
    }

    pub fn find_vroid_exe() -> Result<PathBuf> {
        bail!("Unsupported OS: vrm-ctl currently supports Windows and macOS")
    }

    pub fn find_bridge_dll() -> Result<PathBuf> {
        bail!("Unsupported OS: vrm-ctl currently supports Windows and macOS")
    }

    pub fn find_vroid_pids() -> Vec<u32> {
        Vec::new()
    }

    pub fn launch_vroid_process(_exe_override: Option<&Path>) -> Result<u32> {
        bail!("Unsupported OS: vrm-ctl currently supports Windows and macOS")
    }

    pub fn offline_vroid_data_dirs() -> Result<Vec<PathBuf>> {
        bail!("Unsupported OS: vrm-ctl currently supports Windows and macOS")
    }

    pub fn enrich_local_environment(_report: &mut Value) {}

    pub fn enrich_unattached_session(_pid: u32, _entry: &mut Value) {}

    pub fn install_hint() -> &'static str {
        "vrm-ctl currently supports Windows and macOS."
    }

    pub fn bridge_artifact_name() -> &'static str {
        "vrm_bridge"
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub use unsupported::*;
