//! Zero-dependency async HTTP/1.1 server embedded directly inside `hustle_daemon`.
//!
//! Binds strictly to `127.0.0.1:<port>` (default 4242, override with `HUSTLE_WEB_PORT`).
//! Uses ~0% CPU when idle (sleeping on Tokio's `TcpListener::accept()`).

use anyhow::Result;
use chrono::Local;
use serde::Deserialize;
use std::collections::HashMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::database::connection::Database;
use crate::rules::Rule;
use crate::tracker::context;
use crate::web::analytics;

const DASHBOARD_HTML: &str = include_str!("dashboard.html");

pub fn default_port() -> u16 {
    std::env::var("HUSTLE_WEB_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(4242)
}

/// Spawn the local web dashboard & JSON API server in the background.
pub fn spawn_web_server(database: Database, port: u16) {
    if port == 0 {
        log::info!("Local web dashboard disabled (HUSTLE_WEB_PORT=0)");
        return;
    }

    tokio::spawn(async move {
        let addr = format!("127.0.0.1:{}", port);
        match TcpListener::bind(&addr).await {
            Ok(listener) => {
                log::info!("Local web dashboard listening on http://{}", addr);
                loop {
                    match listener.accept().await {
                        Ok((stream, _)) => {
                            let db = database.clone();
                            tokio::spawn(async move {
                                if let Err(e) = handle_connection(stream, db).await {
                                    log::debug!("HTTP connection error: {}", e);
                                }
                            });
                        }
                        Err(e) => {
                            log::warn!("HTTP accept error: {}", e);
                        }
                    }
                }
            }
            Err(e) => {
                log::warn!("Could not bind local web dashboard on {}: {}", addr, e);
            }
        }
    });
}

struct HttpRequest {
    method: String,
    path: String,
    query: HashMap<String, String>,
    body: String,
}

async fn handle_connection(mut stream: TcpStream, db: Database) -> Result<()> {
    let mut buf = vec![0u8; 65536];
    let n = stream.read(&mut buf).await?;
    if n == 0 {
        return Ok(());
    }

    let raw = String::from_utf8_lossy(&buf[..n]);
    let Some(req) = parse_request(&raw) else {
        write_response(&mut stream, 400, "text/plain", "Bad Request").await?;
        return Ok(());
    };

    // Handle CORS preflight (for browser extension POST /api/ingest/browser)
    if req.method == "OPTIONS" {
        write_response(&mut stream, 204, "text/plain", "").await?;
        return Ok(());
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            write_response(&mut stream, 200, "text/html; charset=utf-8", DASHBOARD_HTML).await?;
        }
        ("GET", "/api/bar") => {
            let (from_ts, to_ts) = range_for_days(1);
            let sessions = db.get_sessions_in_range(from_ts, to_ts, None).await?;
            let live = db.get_latest_session().await.unwrap_or(None);
            let goal_minutes = db.get_daily_goal_minutes().await.unwrap_or(120);
            let today_minutes = db.get_today_total_minutes().await.unwrap_or(0);
            let streak = compute_streak(&db, goal_minutes).await;
            let overview = analytics::build_overview(
                1,
                &sessions,
                live.as_ref(),
                vec![],
                goal_minutes,
                today_minutes,
                streak,
            );
            let payload = serde_json::json!({
                "active_secs": overview.summary.total_active_secs,
                "goal_minutes": overview.summary.goal_minutes,
                "today_minutes": overview.summary.today_minutes,
                "focus_score": overview.summary.focus_score,
                "deep_work_secs": overview.summary.deep_work_secs,
                "streak_days": overview.summary.streak_days,
                "keystrokes": overview.summary.keystrokes,
                "current_app": overview.live_session.as_ref().map(|s| s.app_name.clone()).unwrap_or_default(),
                "project": overview.live_session.as_ref().and_then(|s| s.project.clone()).unwrap_or_default(),
                "is_afk": overview.live_session.as_ref().map(|s| s.is_afk).unwrap_or(false)
            });
            write_response(&mut stream, 200, "application/json", &payload.to_string()).await?;
        }
        ("GET", "/api/overview") => {
            let days = req
                .query
                .get("days")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(1)
                .clamp(1, 365);
            let device_id = req
                .query
                .get("device_id")
                .filter(|s| !s.is_empty() && s.as_str() != "all")
                .map(|s| s.as_str());

            let (from_ts, to_ts) = range_for_days(days);
            let sessions = db.get_sessions_in_range(from_ts, to_ts, device_id).await?;
            let live = db.get_latest_session().await.unwrap_or(None);
            let devices = db.list_devices().await.unwrap_or_default();
            let goal_minutes = db.get_daily_goal_minutes().await.unwrap_or(120);
            let today_minutes = db.get_today_total_minutes().await.unwrap_or(0);
            let streak = compute_streak(&db, goal_minutes).await;

            let overview = analytics::build_overview(
                days,
                &sessions,
                live.as_ref(),
                devices,
                goal_minutes,
                today_minutes,
                streak,
            );
            let json = serde_json::to_string(&overview)?;
            write_response(&mut stream, 200, "application/json", &json).await?;
        }
        ("GET", "/api/sessions") => {
            let days = req
                .query
                .get("days")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(1)
                .clamp(1, 365);
            let limit = req
                .query
                .get("limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(200)
                .min(2000);
            let device_id = req
                .query
                .get("device_id")
                .filter(|s| !s.is_empty() && s.as_str() != "all")
                .map(|s| s.as_str());
            let q = req.query.get("q").map(|s| s.to_lowercase());

            let (from_ts, to_ts) = range_for_days(days);
            let mut sessions = db.get_sessions_in_range(from_ts, to_ts, device_id).await?;
            if let Some(needle) = q.filter(|s| !s.is_empty()) {
                sessions.retain(|s| {
                    s.app_name.to_lowercase().contains(&needle)
                        || s.window_name
                            .as_deref()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&needle)
                        || s.browser_domain
                            .as_deref()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&needle)
                        || s.git_repo
                            .as_deref()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&needle)
                });
            }
            sessions.truncate(limit);
            let json = serde_json::to_string(&sessions)?;
            write_response(&mut stream, 200, "application/json", &json).await?;
        }
        ("GET", "/api/rules") => {
            let rules = db.list_rules().await?;
            let json = serde_json::to_string(&rules)?;
            write_response(&mut stream, 200, "application/json", &json).await?;
        }
        ("POST", "/api/rules") => match serde_json::from_str::<Rule>(&req.body) {
            Ok(rule) => {
                let id = db.create_rule(&rule).await?;
                let json = serde_json::json!({ "id": id }).to_string();
                write_response(&mut stream, 201, "application/json", &json).await?;
            }
            Err(e) => {
                let json = serde_json::json!({ "error": e.to_string() }).to_string();
                write_response(&mut stream, 400, "application/json", &json).await?;
            }
        },
        ("POST", "/api/rules/reapply") => {
            let updated = db.apply_rules_to_all_sessions().await?;
            let json = serde_json::json!({ "updated": updated }).to_string();
            write_response(&mut stream, 200, "application/json", &json).await?;
        }
        ("DELETE", p) if p.starts_with("/api/rules/") => {
            if let Ok(id) = p.trim_start_matches("/api/rules/").parse::<i64>() {
                db.delete_rule(id).await?;
                write_response(&mut stream, 200, "application/json", r#"{"ok":true}"#).await?;
            } else {
                write_response(&mut stream, 400, "application/json", r#"{"error":"invalid id"}"#).await?;
            }
        }
        ("POST", "/api/goal") => {
            #[derive(Deserialize)]
            struct GoalPayload {
                target_minutes: i64,
            }
            match serde_json::from_str::<GoalPayload>(&req.body) {
                Ok(p) if p.target_minutes > 0 && p.target_minutes <= 1440 => {
                    db.set_daily_goal_minutes(p.target_minutes).await?;
                    write_response(&mut stream, 200, "application/json", r#"{"ok":true}"#).await?;
                }
                _ => {
                    write_response(&mut stream, 400, "application/json", r#"{"error":"invalid target_minutes"}"#).await?;
                }
            }
        }
        ("POST", "/api/ingest/browser") => {
            #[derive(Deserialize)]
            struct BrowserIngest {
                url: String,
                title: Option<String>,
            }
            match serde_json::from_str::<BrowserIngest>(&req.body) {
                Ok(payload) => {
                    let domain = context::parse_host_from_url(&payload.url);
                    db.update_latest_browser_context(
                        &payload.url,
                        domain.as_deref(),
                        payload.title.as_deref(),
                    )
                    .await?;
                    write_response(&mut stream, 200, "application/json", r#"{"ok":true}"#).await?;
                }
                Err(e) => {
                    let json = serde_json::json!({ "error": e.to_string() }).to_string();
                    write_response(&mut stream, 400, "application/json", &json).await?;
                }
            }
        }
        ("GET", "/api/export.csv") => {
            let days = req
                .query
                .get("days")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(7)
                .clamp(1, 365);
            let (from_ts, to_ts) = range_for_days(days);
            let sessions = db.get_sessions_in_range(from_ts, to_ts, None).await?;
            let mut csv = String::from(
                "start_time,duration_secs,app_name,window_name,category,project,git_branch,browser_domain,workspace,keystrokes,clicks,productivity_score\n",
            );
            for s in sessions {
                let project = s
                    .git_repo
                    .or(s.terminal_project_name)
                    .or(s.ide_project_name)
                    .unwrap_or_default();
                csv.push_str(&format!(
                    "{},{},{},{},{},{},{},{},{},{},{},{}\n",
                    s.start_time.to_rfc3339(),
                    s.duration,
                    csv_escape(&s.app_name),
                    csv_escape(s.window_name.as_deref().unwrap_or("")),
                    csv_escape(s.category.as_deref().unwrap_or("")),
                    csv_escape(&project),
                    csv_escape(s.git_branch.as_deref().unwrap_or("")),
                    csv_escape(s.browser_domain.as_deref().unwrap_or("")),
                    csv_escape(s.workspace.as_deref().unwrap_or("")),
                    s.keystroke_count.unwrap_or(0),
                    s.mouse_click_count.unwrap_or(0),
                    s.productivity_score.unwrap_or(0),
                ));
            }
            write_response(&mut stream, 200, "text/csv; charset=utf-8", &csv).await?;
        }
        _ => {
            write_response(&mut stream, 404, "application/json", r#"{"error":"not found"}"#).await?;
        }
    }

    Ok(())
}

fn parse_request(raw: &str) -> Option<HttpRequest> {
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
    let first_line = head.lines().next()?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?.to_string();
    let full_path = parts.next()?;

    let (path, query_str) = full_path.split_once('?').unwrap_or((full_path, ""));
    let mut query = HashMap::new();
    for pair in query_str.split('&').filter(|s| !s.is_empty()) {
        if let Some((k, v)) = pair.split_once('=') {
            query.insert(url_decode(k), url_decode(v));
        }
    }

    Some(HttpRequest {
        method,
        path: path.to_string(),
        query,
        body: body.to_string(),
    })
}

fn url_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b as char);
                    i += 3;
                    continue;
                }
            }
            out.push('%');
            i += 1;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

async fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> Result<()> {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    let header = format!(
        "HTTP/1.1 {} {}\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type\r\n\
         Connection: close\r\n\r\n",
        status,
        reason,
        content_type,
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

fn range_for_days(days: i64) -> (i64, i64) {
    let now = Local::now();
    let start_date = now.date_naive() - chrono::Duration::days(days.saturating_sub(1));
    let from_ts = start_date
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(Local)
        .earliest()
        .unwrap_or(now)
        .timestamp();
    (from_ts, now.timestamp() + 60)
}

async fn compute_streak(db: &Database, goal_minutes: i64) -> i64 {
    let totals = db.get_daily_totals_last_n(30).await.unwrap_or_default();
    let map: HashMap<chrono::NaiveDate, i64> = totals.into_iter().collect();
    let mut streak = 0i64;
    let mut day = Local::now().date_naive();
    while map.get(&day).copied().unwrap_or(0) >= goal_minutes && streak < 30 {
        streak += 1;
        day -= chrono::Duration::days(1);
    }
    streak
}

fn csv_escape(val: &str) -> String {
    if val.contains(',') || val.contains('"') || val.contains('\n') {
        format!("\"{}\"", val.replace('"', "\"\""))
    } else {
        val.to_string()
    }
}
