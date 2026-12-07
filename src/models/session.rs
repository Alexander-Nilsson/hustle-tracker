use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

/// A recorded usage session for a single application window.
///
/// Captures the app name, window title, duration, and rich metadata
/// extracted from browsers, terminals, editors, and multiplexers.
/// Designed for multi-device sync via `event_id` (UUIDv7) and `device_id`.
#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct Session {
    pub id: Option<i64>,
    pub event_id: Option<String>,
    pub device_id: Option<String>,
    pub app_name: String,
    pub window_name: Option<String>,
    pub start_time: DateTime<Local>,
    pub duration: i64, // in seconds
    pub category: Option<String>,

    // Browser tracking
    pub browser_url: Option<String>,
    pub browser_page_title: Option<String>,
    pub browser_notification_count: Option<i32>,
    pub browser_page_title_renamed: Option<String>,
    pub browser_page_title_category: Option<String>,

    // Terminal tracking
    pub terminal_username: Option<String>,
    pub terminal_hostname: Option<String>,
    pub terminal_directory: Option<String>,
    pub terminal_project_name: Option<String>,
    pub terminal_directory_renamed: Option<String>,
    pub terminal_directory_category: Option<String>,

    // Editor tracking
    pub editor_filename: Option<String>,
    pub editor_filepath: Option<String>,
    pub editor_project_path: Option<String>,
    pub editor_language: Option<String>,
    pub editor_filename_renamed: Option<String>,
    pub editor_filename_category: Option<String>,

    // Multiplexer tracking
    pub tmux_window_name: Option<String>,
    pub tmux_pane_count: Option<i32>,
    pub terminal_multiplexer: Option<String>,
    pub tmux_window_name_renamed: Option<String>,
    pub tmux_window_name_category: Option<String>,

    // IDE tracking
    pub ide_project_name: Option<String>,
    pub ide_file_open: Option<String>,
    pub ide_workspace: Option<String>,

    // Metadata
    pub parsed_data: Option<sqlx::types::JsonValue>,
    pub parsing_success: Option<bool>,

    // AFK tracking
    pub is_afk: Option<bool>,

    // IDLE tracking: true if AFK for 10+ minutes with zero input
    pub is_idle: Option<bool>,

    // Accumulated idle time in this session (seconds) - doesn't reset when user returns
    pub idle_accumulation_secs: Option<i64>,

    // Lightweight input metrics (aggregated, not per-key)
    pub keystroke_count: Option<i64>,
    pub backspace_count: Option<i64>,
    pub mouse_click_count: Option<i64>,
    pub scroll_ticks: Option<i64>,

    // Multi-device sync watermark (UTC epoch seconds, NULL = not yet synced)
    pub synced_at: Option<i64>,

    // Rich environment & productivity context (Phase 2)
    pub workspace: Option<String>,
    pub monitor: Option<String>,
    pub git_repo: Option<String>,
    pub git_branch: Option<String>,
    pub browser_domain: Option<String>,
    pub productivity_score: Option<i32>,
}
