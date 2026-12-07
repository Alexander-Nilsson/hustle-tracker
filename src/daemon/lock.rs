//! Single-instance lockfile guard for `hustle_daemon`.
//!
//! Prevents multiple daemon instances from double-tracking into SQLite, and
//! allows the TUI / Web UI to check whether the daemon is currently active.

use anyhow::{bail, Result};
use std::fs;
use std::path::{Path, PathBuf};

pub struct DaemonLock {
    path: PathBuf,
}

impl DaemonLock {
    /// Acquire the single-instance lockfile, failing if another live daemon holds it.
    pub fn acquire(path: &Path) -> Result<Self> {
        if let Some(pid) = read_running_pid(path) {
            bail!(
                "hustle_daemon is already running (PID {}). Lockfile: {}",
                pid,
                path.display()
            );
        }

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, format!("{}\n", std::process::id()))?;

        Ok(Self {
            path: path.to_path_buf(),
        })
    }
}

impl Drop for DaemonLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Returns `Some(pid)` if a live daemon process holds the lockfile, or `None`.
pub fn read_running_pid(path: &Path) -> Option<u32> {
    let contents = fs::read_to_string(path).ok()?;
    let pid: u32 = contents.trim().parse().ok()?;
    if is_pid_alive(pid) {
        Some(pid)
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn is_pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{}", pid)).exists()
}

#[cfg(not(target_os = "linux"))]
fn is_pid_alive(_pid: u32) -> bool {
    // Conservative fallback on non-Linux
    true
}
