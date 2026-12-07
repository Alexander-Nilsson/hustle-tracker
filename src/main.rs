//! Hustle Tracker — read-only TUI dashboard viewer.
//!
//! Reads activity data recorded by `hustle_daemon` from the local SQLite (WAL)
//! database without duplicating window tracking.

use anyhow::Result;
use clap::Command;
use dotenvy::dotenv;
use hustle_tracker::config::settings::Settings;
use hustle_tracker::database::connection::Database;
use hustle_tracker::ui::app::App;
use std::env;
use std::fs::OpenOptions;

#[tokio::main]
async fn main() -> Result<()> {
    let _matches = Command::new("Hustle Tracker")
        .version(env!("CARGO_PKG_VERSION"))
        .about("View your tracked application usage (read-only TUI companion to hustle_daemon)")
        .get_matches();

    dotenv().ok();

    let debug_enabled = env::var("DEBUG_LOGS_ENABLED")
        .ok()
        .and_then(|v| v.parse::<bool>().ok())
        .unwrap_or(false);

    if debug_enabled {
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open("app.log")
            .expect("Failed to open app.log");

        env_logger::Builder::from_env(
            env_logger::Env::default().default_filter_or("hustle_tracker=debug"),
        )
        .target(env_logger::Target::Pipe(Box::new(log_file)))
        .init();
    } else {
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("off")).init();
    }

    let settings = Settings::init()?;
    let database = Database::new(&settings.database_url).await?;

    let mut app = App::new(database, &settings);
    app.run().await?;

    Ok(())
}
