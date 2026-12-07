//! System power / suspend event listener (Linux systemd-logind via D-Bus).
//!
//! Ensures sessions are cleanly split when the machine suspends or wakes so
//! sleep time is never erroneously attributed to the last focused window.

use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerEvent {
    Suspending,
    Resumed,
}

pub fn spawn_power_listener(tx: mpsc::Sender<PowerEvent>) {
    #[cfg(target_os = "linux")]
    tokio::spawn(async move {
        if let Err(e) = listen_logind_sleep(tx).await {
            log::debug!("systemd-logind sleep listener unavailable: {}", e);
        }
    });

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
