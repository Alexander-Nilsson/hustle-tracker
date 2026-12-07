use anyhow::Result;
use std::env;
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

/// Runtime settings resolved from environment variables and the local data directory.
#[derive(Debug, Clone)]
pub struct Settings {
    pub data_dir: PathBuf,
    pub database_path: PathBuf,
    pub database_url: String,
    pub device_id: String,
    pub device_name: String,
    pub lock_path: PathBuf,
}

impl Settings {
    /// Returns the application data directory.
    /// Linux:   ~/.local/share/hustle-tracker/
    /// macOS:   ~/Library/Application Support/hustle-tracker/
    /// Windows: %APPDATA%\hustle-tracker\
    pub fn default_data_dir() -> PathBuf {
        if let Ok(custom) = env::var("HUSTLE_DATA_DIR") {
            return PathBuf::from(custom);
        }
        let base = dirs::data_dir().unwrap_or_else(|| env::current_dir().unwrap());
        base.join("hustle-tracker")
    }

    /// Initialize settings, ensuring the data directory and persistent device ID exist.
    pub fn init() -> Result<Self> {
        let data_dir = Self::default_data_dir();
        fs::create_dir_all(&data_dir)?;

        // Load persistent `.env` from data_dir (e.g. %APPDATA%\hustle-tracker\.env on Windows
        // or ~/.local/share/hustle-tracker/.env on Linux) so sync & bind settings work cleanly
        // when launched from startup/autostart.
        let data_env = data_dir.join(".env");
        if data_env.exists() {
            let _ = dotenvy::from_path(&data_env);
        }

        let database_path = if let Ok(p) = env::var("HUSTLE_DB_PATH") {
            let path = PathBuf::from(p);
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)?;
                }
            }
            path
        } else {
            data_dir.join("data.db")
        };

        let database_url = format!("sqlite://{}?mode=rwc", database_path.display());

        let device_id = Self::load_or_create_device_id(&data_dir)?;
        let device_name = env::var("HUSTLE_DEVICE_NAME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(Self::detect_hostname);

        let lock_path = data_dir.join("daemon.lock");

        Ok(Self {
            data_dir,
            database_path,
            database_url,
            device_id,
            device_name,
            lock_path,
        })
    }

    fn load_or_create_device_id(data_dir: &PathBuf) -> Result<String> {
        let id_file = data_dir.join("device_id");
        if let Ok(existing) = fs::read_to_string(&id_file) {
            let trimmed = existing.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }
        let new_id = Uuid::now_v7().to_string();
        fs::write(&id_file, &new_id)?;
        Ok(new_id)
    }

    fn detect_hostname() -> String {
        if let Ok(h) = fs::read_to_string("/etc/hostname") {
            let trimmed = h.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        env::var("HOSTNAME")
            .or_else(|_| env::var("COMPUTERNAME"))
            .unwrap_or_else(|_| "local-machine".to_string())
    }

    /// Returns the OS identifier string stored in the `devices` table.
    pub fn current_os() -> &'static str {
        std::env::consts::OS
    }
}
