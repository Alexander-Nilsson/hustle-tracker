//! Native event-driven Hyprland IPC client (Linux only; no-op stub on Windows/macOS).
//!
//! Connects directly to Hyprland's Unix sockets (`.socket2.sock` for live events
//! and `.socket.sock` for on-demand queries) — zero `hyprctl` subprocesses and
//! ~0% CPU when idle.

use anyhow::{anyhow, Result};
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveWindow {
    pub app_name: String,
    pub window_title: Option<String>,
    pub pid: Option<u64>,
    pub workspace: Option<String>,
    pub monitor: Option<String>,
}

#[cfg(target_os = "linux")]
mod unix_impl {
    use super::*;
    use std::env;
    use std::path::PathBuf;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    #[derive(serde::Deserialize, Debug, Default)]
    struct HyprlandWorkspace {
        #[serde(default)]
        name: String,
    }

    #[derive(serde::Deserialize, Debug)]
    struct HyprlandActiveWindowJson {
        #[serde(default)]
        class: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        pid: Option<i64>,
        #[serde(default)]
        workspace: Option<HyprlandWorkspace>,
        #[serde(default)]
        monitor: Option<i64>,
    }

    pub fn is_hyprland() -> bool {
        env::var("HYPRLAND_INSTANCE_SIGNATURE")
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    }

    fn hypr_socket_path(socket_name: &str) -> Result<PathBuf> {
        let sig = env::var("HYPRLAND_INSTANCE_SIGNATURE")
            .map_err(|_| anyhow!("HYPRLAND_INSTANCE_SIGNATURE not set"))?;

        if let Ok(runtime_dir) = env::var("XDG_RUNTIME_DIR") {
            let p = PathBuf::from(&runtime_dir)
                .join("hypr")
                .join(&sig)
                .join(socket_name);
            if p.exists() {
                return Ok(p);
            }
        }

        let tmp_path = PathBuf::from("/tmp")
            .join("hypr")
            .join(&sig)
            .join(socket_name);
        if tmp_path.exists() {
            return Ok(tmp_path);
        }

        Err(anyhow!("Hyprland IPC socket '{}' not found", socket_name))
    }

    pub async fn query_active_window() -> Result<ActiveWindow> {
        let path = hypr_socket_path(".socket.sock")?;
        let mut stream = UnixStream::connect(&path).await?;
        stream.write_all(b"j/activewindow").await?;
        stream.shutdown().await?;

        let mut buf = Vec::with_capacity(1024);
        stream.read_to_end(&mut buf).await?;

        let parsed: HyprlandActiveWindowJson = serde_json::from_slice(&buf)?;
        if parsed.class.is_empty() {
            return Err(anyhow!("No focused window in Hyprland"));
        }

        let window_title = if parsed.title.is_empty() {
            None
        } else {
            Some(parsed.title)
        };
        let pid = parsed.pid.and_then(|p| if p > 0 { Some(p as u64) } else { None });
        let workspace = parsed.workspace.map(|w| w.name).filter(|s| !s.is_empty());
        let monitor = parsed.monitor.map(|m| format!("monitor-{}", m));

        Ok(ActiveWindow {
            app_name: parsed.class,
            window_title,
            pid,
            workspace,
            monitor,
        })
    }

    pub fn spawn_event_listener(tx: mpsc::Sender<ActiveWindow>) {
        tokio::spawn(async move {
            let mut backoff_secs = 1u64;
            loop {
                match run_event_stream(&tx).await {
                    Ok(()) => {
                        log::info!("Hyprland event stream closed; reconnecting...");
                        backoff_secs = 1;
                    }
                    Err(e) => {
                        log::warn!(
                            "Hyprland event stream error ({}); retrying in {}s...",
                            e,
                            backoff_secs
                        );
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(30);
            }
        });
    }

    async fn run_event_stream(tx: &mpsc::Sender<ActiveWindow>) -> Result<()> {
        let path = hypr_socket_path(".socket2.sock")?;
        let stream = UnixStream::connect(&path).await?;
        let mut lines = BufReader::new(stream).lines();

        log::info!("Connected to Hyprland event socket: {}", path.display());

        if let Ok(initial) = query_active_window().await {
            let _ = tx.send(initial).await;
        }

        while let Some(line) = lines.next_line().await? {
            if let Some(payload) = line.strip_prefix("activewindow>>") {
                if let Some((class, title)) = payload.split_once(',') {
                    if !class.is_empty() {
                        let window = match query_active_window().await {
                            Ok(full) => full,
                            Err(_) => ActiveWindow {
                                app_name: class.to_string(),
                                window_title: if title.is_empty() {
                                    None
                                } else {
                                    Some(title.to_string())
                                },
                                pid: None,
                                workspace: None,
                                monitor: None,
                            },
                        };
                        if tx.send(window).await.is_err() {
                            return Ok(());
                        }
                    }
                }
            } else if line.starts_with("windowtitlev2>>") || line.starts_with("windowtitle>>") {
                if let Ok(win) = query_active_window().await {
                    if tx.send(win).await.is_err() {
                        return Ok(());
                    }
                }
            }
        }

        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub use unix_impl::{is_hyprland, query_active_window, spawn_event_listener};

#[cfg(not(target_os = "linux"))]
pub fn is_hyprland() -> bool {
    false
}

#[cfg(not(target_os = "linux"))]
pub async fn query_active_window() -> Result<ActiveWindow> {
    Err(anyhow!("Hyprland is only available on Linux"))
}

#[cfg(not(target_os = "linux"))]
pub fn spawn_event_listener(_tx: mpsc::Sender<ActiveWindow>) {}
