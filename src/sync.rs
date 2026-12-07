//! Lightweight offline-first multi-device sync client.
//!
//! When `HUSTLE_SYNC_URL` (e.g. `http://100.x.y.z:4242`) and `HUSTLE_SYNC_TOKEN`
//! are configured, periodically pushes unsynced local SQLite sessions to the
//! hub daemon's `POST /api/sync/push` endpoint and marks them synced on 200 OK.
//! Uses pure Tokio TCP (zero extra HTTP client dependencies).

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::config::settings::Settings;
use crate::database::connection::Database;
use crate::models::session::Session;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncDevice {
    pub id: String,
    pub name: String,
    pub os: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPushPayload {
    pub device: SyncDevice,
    pub sessions: Vec<Session>,
}

/// Spawn the background sync loop if `HUSTLE_SYNC_URL` is configured.
pub fn spawn_sync_worker(database: Database, settings: &Settings) {
    let Ok(sync_url) = std::env::var("HUSTLE_SYNC_URL") else {
        return;
    };
    let sync_url = sync_url.trim().trim_end_matches('/').to_string();
    if sync_url.is_empty() {
        return;
    }

    let token = std::env::var("HUSTLE_SYNC_TOKEN")
        .unwrap_or_default()
        .trim()
        .to_string();
    let device = SyncDevice {
        id: settings.device_id.clone(),
        name: settings.device_name.clone(),
        os: Settings::current_os().to_string(),
    };

    log::info!("Multi-device sync enabled -> {}/api/sync/push", sync_url);

    tokio::spawn(async move {
        // Short initial delay so startup stays instant
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            interval.tick().await;
            if let Err(e) = sync_once(&database, &sync_url, &token, &device).await {
                log::debug!("Sync push skipped/deferred: {}", e);
            }
        }
    });
}

/// Perform one batch push (up to 200 unsynced sessions) to `base_url`.
pub async fn sync_once(
    database: &Database,
    base_url: &str,
    token: &str,
    device: &SyncDevice,
) -> Result<usize> {
    let sessions = database.get_unsynced_sessions(200).await?;
    if sessions.is_empty() {
        return Ok(0);
    }

    let event_ids: Vec<String> = sessions
        .iter()
        .filter_map(|s| s.event_id.clone())
        .collect();

    let payload = SyncPushPayload {
        device: device.clone(),
        sessions,
    };
    let body = serde_json::to_string(&payload)?;

    post_json(base_url, "/api/sync/push", token, &body).await?;

    let now_ts = chrono::Utc::now().timestamp();
    database.mark_sessions_synced(&event_ids, now_ts).await?;

    log::info!("Synced {} sessions to {}", event_ids.len(), base_url);
    Ok(event_ids.len())
}

async fn post_json(base_url: &str, path: &str, token: &str, body: &str) -> Result<()> {
    let addr = parse_http_host_port(base_url)?;
    let mut stream =
        tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&addr)).await??;

    let mut req = format!(
        "POST {} HTTP/1.1\r\n\
         Host: {}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n",
        path,
        addr,
        body.len()
    );
    if !token.is_empty() {
        req.push_str(&format!("Authorization: Bearer {}\r\n", token));
    }
    req.push_str("\r\n");

    stream.write_all(req.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.flush().await?;

    let mut resp = Vec::with_capacity(512);
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut resp)).await??;
    let resp_str = String::from_utf8_lossy(&resp);
    let status_line = resp_str.lines().next().unwrap_or("");
    if status_line.contains(" 200 ") || status_line.contains(" 201 ") {
        Ok(())
    } else {
        Err(anyhow!("Sync hub rejected push: {}", status_line))
    }
}

fn parse_http_host_port(url: &str) -> Result<String> {
    let stripped = url
        .trim()
        .strip_prefix("http://")
        .ok_or_else(|| anyhow!("HUSTLE_SYNC_URL must start with http:// (use Tailscale/LAN IP)"))?;
    let host_port = stripped.split('/').next().unwrap_or("");
    if host_port.is_empty() {
        return Err(anyhow!("Invalid HUSTLE_SYNC_URL host"));
    }
    if host_port.contains(':') {
        Ok(host_port.to_string())
    } else {
        Ok(format!("{}:80", host_port))
    }
}
