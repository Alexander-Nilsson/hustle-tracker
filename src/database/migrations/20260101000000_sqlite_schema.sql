-- Unified SQLite schema designed for ultra-low local overhead and future multi-device sync.

CREATE TABLE IF NOT EXISTS devices (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    os TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    last_seen_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

CREATE TABLE IF NOT EXISTS sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT UNIQUE,
    device_id TEXT,
    app_name TEXT NOT NULL,
    window_name TEXT,
    start_time TEXT NOT NULL,
    start_time_ts INTEGER NOT NULL,
    duration INTEGER NOT NULL DEFAULT 0,
    category TEXT,

    -- Browser tracking
    browser_url TEXT,
    browser_page_title TEXT,
    browser_notification_count INTEGER,
    browser_page_title_renamed TEXT,
    browser_page_title_category TEXT,

    -- Terminal tracking
    terminal_username TEXT,
    terminal_hostname TEXT,
    terminal_directory TEXT,
    terminal_project_name TEXT,
    terminal_directory_renamed TEXT,
    terminal_directory_category TEXT,

    -- Editor tracking
    editor_filename TEXT,
    editor_filepath TEXT,
    editor_project_path TEXT,
    editor_language TEXT,
    editor_filename_renamed TEXT,
    editor_filename_category TEXT,

    -- Multiplexer tracking
    tmux_window_name TEXT,
    tmux_pane_count INTEGER,
    terminal_multiplexer TEXT,
    tmux_window_name_renamed TEXT,
    tmux_window_name_category TEXT,

    -- IDE tracking
    ide_project_name TEXT,
    ide_file_open TEXT,
    ide_workspace TEXT,

    -- Metadata
    parsed_data TEXT,
    parsing_success INTEGER,

    -- AFK & IDLE tracking
    is_afk INTEGER DEFAULT 0,
    is_idle INTEGER DEFAULT 0,
    idle_accumulation_secs INTEGER DEFAULT 0,

    -- Lightweight input metrics (aggregated, not per-key)
    keystroke_count INTEGER DEFAULT 0,
    backspace_count INTEGER DEFAULT 0,
    mouse_click_count INTEGER DEFAULT 0,
    scroll_ticks INTEGER DEFAULT 0,

    -- Sync watermark (UTC epoch seconds, NULL = unsynced)
    synced_at INTEGER,

    -- Rich environment & productivity context
    workspace TEXT,
    monitor TEXT,
    git_repo TEXT,
    git_branch TEXT,
    browser_domain TEXT,
    productivity_score INTEGER DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_sessions_start_time_ts ON sessions(start_time_ts DESC);
CREATE INDEX IF NOT EXISTS idx_sessions_device_start ON sessions(device_id, start_time_ts DESC);
CREATE INDEX IF NOT EXISTS idx_sessions_app_name ON sessions(app_name);
CREATE INDEX IF NOT EXISTS idx_sessions_category ON sessions(category);
CREATE INDEX IF NOT EXISTS idx_sessions_afk_idle ON sessions(is_afk, is_idle, start_time_ts DESC);
CREATE INDEX IF NOT EXISTS idx_sessions_synced_at ON sessions(synced_at) WHERE synced_at IS NULL;

CREATE TABLE IF NOT EXISTS rules (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 100,
    match_field TEXT NOT NULL,
    match_pattern TEXT NOT NULL,
    is_regex INTEGER NOT NULL DEFAULT 0,
    category TEXT,
    project_override TEXT,
    productivity_score INTEGER,
    is_excluded INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

CREATE INDEX IF NOT EXISTS idx_rules_priority ON rules(priority DESC, id ASC);

CREATE TABLE IF NOT EXISTS app_renames (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    original_app_name TEXT NOT NULL UNIQUE,
    renamed_app_name TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

CREATE INDEX IF NOT EXISTS idx_app_renames_original ON app_renames(original_app_name);

CREATE TABLE IF NOT EXISTS daily_goals (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    target_minutes INTEGER NOT NULL DEFAULT 120,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

INSERT INTO daily_goals (target_minutes)
SELECT 120 WHERE NOT EXISTS (SELECT 1 FROM daily_goals);
