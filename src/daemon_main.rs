#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! Hustle Tracker daemon — ultra-lightweight background activity collector.
//!
//! Runs continuously in the background, capturing window focus changes via
//! native compositor events (Hyprland Unix socket) and lock-free `evdev`
//! input metrics, storing everything in local embedded SQLite (WAL mode).

use anyhow::Result;
use dotenvy::dotenv;
use hustle_tracker::config::settings::Settings;
use hustle_tracker::daemon::lock::DaemonLock;
use hustle_tracker::daemon::service::Daemon;
use hustle_tracker::database::connection::Database;
use std::env;
use std::fs::OpenOptions;

#[tokio::main]
async fn main() -> Result<()> {
    dotenv().ok();

    let debug_enabled = env::var("DEBUG_LOGS_ENABLED")
        .ok()
        .and_then(|v| v.parse::<bool>().ok())
        .unwrap_or(false);

    if debug_enabled {
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open("daemon.log")
            .expect("Failed to open daemon.log");

        env_logger::Builder::from_env(
            env_logger::Env::default().default_filter_or("hustle_tracker=debug,hustle_daemon=debug"),
        )
        .target(env_logger::Target::Pipe(Box::new(log_file)))
        .init();
    } else {
        env_logger::Builder::from_env(
            env_logger::Env::default().default_filter_or("warn"),
        )
        .init();
    }

    let settings = Settings::init()?;

    // Enforce single-instance daemon so sessions are never double-tracked
    let _lock = DaemonLock::acquire(&settings.lock_path)?;

    log::info!(
        "Starting hustle_daemon (device='{}' id={}, db={})",
        settings.device_name,
        settings.device_id,
        settings.database_path.display()
    );

    let database = Database::new(&settings.database_url).await?;
    database
        .register_device(
            &settings.device_id,
            &settings.device_name,
            Settings::current_os(),
        )
        .await?;

    // Start zero-idle-overhead local web dashboard & multi-device sync hub
    let web_port = hustle_tracker::web::server::default_port();
    hustle_tracker::web::server::spawn_web_server(database.clone(), web_port);

    // Start offline-first sync client if HUSTLE_SYNC_URL is configured
    hustle_tracker::sync::spawn_sync_worker(database.clone(), &settings);

    let mut daemon = Daemon::new(database, &settings);
    daemon.run().await?;

    Ok(())
}
