//! System power, suspend, and screen-lock event listener (Linux systemd-logind via D-Bus).
//!
//! Subscribes to:
//! - `org.freedesktop.login1.Manager::PrepareForSleep(bool)` (suspend / resume)
//! - `org.freedesktop.login1.Session::Lock` / `Unlock`
//! - `org.freedesktop.login1.Session` `LockedHint` property changes (catches `hyprlock`
//!   and `omarchy system lock` cleanly)
//!
//! Ensures sleep and lock-screen time is never attributed to the last focused window.

use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerEvent {
    Suspending,
    Resumed,
    Locked,
    Unlocked,
}

pub fn spawn_power_listener(tx: mpsc::Sender<PowerEvent>) {
    #[cfg(target_os = "linux")]
    {
        let tx_sleep = tx.clone();
        tokio::spawn(async move {
            if let Err(e) = listen_logind_sleep(tx_sleep).await {
                log::debug!("systemd-logind sleep listener unavailable: {}", e);
            }
        });

        tokio::spawn(async move {
            if let Err(e) = listen_logind_lock(tx).await {
                log::debug!("systemd-logind lock listener unavailable: {}", e);
            }
        });
    }

    #[cfg(not(target_os = "linux"))]
    let _ = tx;
}

#[cfg(target_os = "linux")]
async fn listen_logind_sleep(tx: mpsc::Sender<PowerEvent>) -> anyhow::Result<()> {
    use futures_util::StreamExt;

    let conn = zbus::Connection::system().await?;
    let proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;

    let mut stream = proxy.receive_signal("PrepareForSleep").await?;
    log::info!("Subscribed to systemd-logind PrepareForSleep signals");

    while let Some(msg) = stream.next().await {
        if let Ok(going_to_sleep) = msg.body().deserialize::<bool>() {
            let ev = if going_to_sleep {
                PowerEvent::Suspending
            } else {
                PowerEvent::Resumed
            };
            if tx.send(ev).await.is_err() {
                break;
            }
        }
    }

    Ok(())
}

#[cfg(target_os = "linux")]
async fn listen_logind_lock(tx: mpsc::Sender<PowerEvent>) -> anyhow::Result<()> {
    use futures_util::StreamExt;
    use std::collections::HashMap;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue};

    let conn = zbus::Connection::system().await?;
    let manager = zbus::Proxy::new(
        &conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;

    // Resolve current session object path (prefer XDG_SESSION_ID, fall back to GetSessionByPID)
    let session_path: OwnedObjectPath = if let Ok(sid) = std::env::var("XDG_SESSION_ID") {
        match manager.call("GetSession", &(sid.as_str(),)).await {
            Ok(p) => p,
            Err(_) => manager.call("GetSessionByPID", &(std::process::id(),)).await?,
        }
    } else {
        manager.call("GetSessionByPID", &(std::process::id(),)).await?
    };

    log::info!(
        "Subscribed to systemd-logind session lock signals on {}",
        session_path.as_str()
    );

    let session_proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.login1",
        session_path.clone(),
        "org.freedesktop.login1.Session",
    )
    .await?;

    let props_proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.login1",
        session_path,
        "org.freedesktop.DBus.Properties",
    )
    .await?;

    let mut lock_stream = session_proxy.receive_signal("Lock").await?;
    let mut unlock_stream = session_proxy.receive_signal("Unlock").await?;
    let mut props_stream = props_proxy.receive_signal("PropertiesChanged").await?;

    loop {
        tokio::select! {
            Some(_) = lock_stream.next() => {
                if tx.send(PowerEvent::Locked).await.is_err() {
                    break;
                }
            }
            Some(_) = unlock_stream.next() => {
                if tx.send(PowerEvent::Unlocked).await.is_err() {
                    break;
                }
            }
            Some(msg) = props_stream.next() => {
                if let Ok((_iface, changed, _invalidated)) = msg
                    .body()
                    .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                {
                    if let Some(val) = changed.get("LockedHint") {
                        if let Ok(locked) = bool::try_from(val) {
                            let ev = if locked {
                                PowerEvent::Locked
                            } else {
                                PowerEvent::Unlocked
                            };
                            if tx.send(ev).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
            else => break,
        }
    }

    Ok(())
}
