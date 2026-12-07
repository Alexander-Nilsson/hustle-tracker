use anyhow::Result;
use chrono::{Local, NaiveDate};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous};
use std::str::FromStr;
use std::time::Duration;
use uuid::Uuid;

use crate::models::session::Session;
use crate::rules::{self, Rule};

const SCHEMA_SQL: &str = include_str!("migrations/20260101000000_sqlite_schema.sql");

const SESSION_COLUMNS: &str = r#"
    id, event_id, device_id, app_name, window_name, start_time, duration, category,
    browser_url, browser_page_title, browser_notification_count,
    browser_page_title_renamed, browser_page_title_category,
    terminal_username, terminal_hostname, terminal_directory, terminal_project_name,
    terminal_directory_renamed, terminal_directory_category,
    editor_filename, editor_filepath, editor_project_path, editor_language,
    editor_filename_renamed, editor_filename_category,
    tmux_window_name, tmux_pane_count, terminal_multiplexer,
    tmux_window_name_renamed, tmux_window_name_category,
    ide_project_name, ide_file_open, ide_workspace,
    parsed_data, parsing_success, is_afk, is_idle, idle_accumulation_secs,
    keystroke_count, backspace_count, mouse_click_count, scroll_ticks, synced_at,
    workspace, monitor, git_repo, git_branch, browser_domain, productivity_score
"#;

#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize, serde::Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub os: String,
    pub created_at: String,
    pub last_seen_at: String,
}

/// Embedded SQLite (WAL mode) database wrapper shared by the daemon, TUI, and web UI.
#[derive(Clone)]
pub struct Database {
    pool: SqlitePool,
}

impl Database {
    /// Open or create the SQLite database at `database_url` (e.g. `sqlite:///path/to/data.db?mode=rwc` or `sqlite::memory:`).
    pub async fn new(database_url: &str) -> Result<Self> {
        let options = SqliteConnectOptions::from_str(database_url)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5))
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await?;

        // Extra low-overhead pragmas
        sqlx::query("PRAGMA temp_store = MEMORY;").execute(&pool).await?;
        sqlx::query("PRAGMA cache_size = -4000;").execute(&pool).await?; // ~4MB page cache

        sqlx::raw_sql(SCHEMA_SQL).execute(&pool).await?;
        Self::ensure_phase2_columns(&pool).await?;

        Ok(Self { pool })
    }

    async fn ensure_phase2_columns(pool: &SqlitePool) -> Result<()> {
        let cols: Vec<(i64, String)> = sqlx::query_as("SELECT cid, name FROM pragma_table_info('sessions')")
            .fetch_all(pool)
            .await?;
        let existing: std::collections::HashSet<String> = cols.into_iter().map(|(_, n)| n).collect();
        let additions = [
            ("workspace", "ALTER TABLE sessions ADD COLUMN workspace TEXT"),
            ("monitor", "ALTER TABLE sessions ADD COLUMN monitor TEXT"),
            ("git_repo", "ALTER TABLE sessions ADD COLUMN git_repo TEXT"),
            ("git_branch", "ALTER TABLE sessions ADD COLUMN git_branch TEXT"),
            ("browser_domain", "ALTER TABLE sessions ADD COLUMN browser_domain TEXT"),
            ("productivity_score", "ALTER TABLE sessions ADD COLUMN productivity_score INTEGER DEFAULT 0"),
        ];
        for (name, stmt) in additions {
            if !existing.contains(name) {
                sqlx::query(stmt).execute(pool).await?;
            }
        }
        Ok(())
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Register or update the local device entry.
    pub async fn register_device(&self, device_id: &str, name: &str, os: &str) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO devices (id, name, os)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                os = excluded.os,
                last_seen_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
            "#,
        )
        .bind(device_id)
        .bind(name)
        .bind(os)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn insert_session(&self, session: &Session) -> Result<i64> {
        let event_id = session
            .event_id
            .clone()
            .unwrap_or_else(|| Uuid::now_v7().to_string());
        let start_time_ts = session.start_time.timestamp();

        let result = sqlx::query(
            r#"
            INSERT INTO sessions (
                event_id, device_id, app_name, window_name, start_time, start_time_ts, duration, category,
                browser_url, browser_page_title, browser_notification_count,
                browser_page_title_renamed, browser_page_title_category,
                terminal_username, terminal_hostname, terminal_directory, terminal_project_name,
                terminal_directory_renamed, terminal_directory_category,
                editor_filename, editor_filepath, editor_project_path, editor_language,
                editor_filename_renamed, editor_filename_category,
                tmux_window_name, tmux_pane_count, terminal_multiplexer,
                tmux_window_name_renamed, tmux_window_name_category,
                ide_project_name, ide_file_open, ide_workspace,
                parsed_data, parsing_success, is_afk, is_idle, idle_accumulation_secs,
                keystroke_count, backspace_count, mouse_click_count, scroll_ticks, synced_at,
                workspace, monitor, git_repo, git_branch, browser_domain, productivity_score
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17, ?18, ?19,
                ?20, ?21, ?22, ?23, ?24, ?25,
                ?26, ?27, ?28, ?29, ?30,
                ?31, ?32, ?33,
                ?34, ?35, ?36, ?37, ?38,
                ?39, ?40, ?41, ?42, ?43,
                ?44, ?45, ?46, ?47, ?48, ?49
            )
            "#,
        )
        .bind(&event_id)
        .bind(&session.device_id)
        .bind(&session.app_name)
        .bind(&session.window_name)
        .bind(session.start_time)
        .bind(start_time_ts)
        .bind(session.duration)
        .bind(&session.category)
        .bind(&session.browser_url)
        .bind(&session.browser_page_title)
        .bind(session.browser_notification_count)
        .bind(&session.browser_page_title_renamed)
        .bind(&session.browser_page_title_category)
        .bind(&session.terminal_username)
        .bind(&session.terminal_hostname)
        .bind(&session.terminal_directory)
        .bind(&session.terminal_project_name)
        .bind(&session.terminal_directory_renamed)
        .bind(&session.terminal_directory_category)
        .bind(&session.editor_filename)
        .bind(&session.editor_filepath)
        .bind(&session.editor_project_path)
        .bind(&session.editor_language)
        .bind(&session.editor_filename_renamed)
        .bind(&session.editor_filename_category)
        .bind(&session.tmux_window_name)
        .bind(session.tmux_pane_count)
        .bind(&session.terminal_multiplexer)
        .bind(&session.tmux_window_name_renamed)
        .bind(&session.tmux_window_name_category)
        .bind(&session.ide_project_name)
        .bind(&session.ide_file_open)
        .bind(&session.ide_workspace)
        .bind(&session.parsed_data)
        .bind(session.parsing_success)
        .bind(session.is_afk)
        .bind(session.is_idle)
        .bind(session.idle_accumulation_secs)
        .bind(session.keystroke_count)
        .bind(session.backspace_count)
        .bind(session.mouse_click_count)
        .bind(session.scroll_ticks)
        .bind(session.synced_at)
        .bind(&session.workspace)
        .bind(&session.monitor)
        .bind(&session.git_repo)
        .bind(&session.git_branch)
        .bind(&session.browser_domain)
        .bind(session.productivity_score)
        .execute(&self.pool)
        .await?;

        Ok(result.last_insert_rowid())
    }

    pub async fn update_session(&self, session: &Session) -> Result<()> {
        let id = session
            .id
            .ok_or_else(|| anyhow::anyhow!("Cannot update session without ID"))?;

        sqlx::query(
            r#"
            UPDATE sessions SET
                app_name = ?1, window_name = ?2, duration = ?3, category = ?4,
                browser_url = ?5, browser_page_title = ?6, browser_notification_count = ?7,
                browser_page_title_renamed = ?8, browser_page_title_category = ?9,
                terminal_username = ?10, terminal_hostname = ?11, terminal_directory = ?12, terminal_project_name = ?13,
                terminal_directory_renamed = ?14, terminal_directory_category = ?15,
                editor_filename = ?16, editor_filepath = ?17, editor_project_path = ?18, editor_language = ?19,
                editor_filename_renamed = ?20, editor_filename_category = ?21,
                tmux_window_name = ?22, tmux_pane_count = ?23, terminal_multiplexer = ?24,
                tmux_window_name_renamed = ?25, tmux_window_name_category = ?26,
                ide_project_name = ?27, ide_file_open = ?28, ide_workspace = ?29,
                parsed_data = ?30, parsing_success = ?31, is_afk = ?32, is_idle = ?33, idle_accumulation_secs = ?34,
                keystroke_count = ?35, backspace_count = ?36,
                mouse_click_count = ?37, scroll_ticks = ?38, synced_at = NULL,
                workspace = ?39, monitor = ?40, git_repo = ?41, git_branch = ?42,
                browser_domain = ?43, productivity_score = ?44
            WHERE id = ?45
            "#,
        )
        .bind(&session.app_name)
        .bind(&session.window_name)
        .bind(session.duration)
        .bind(&session.category)
        .bind(&session.browser_url)
        .bind(&session.browser_page_title)
        .bind(session.browser_notification_count)
        .bind(&session.browser_page_title_renamed)
        .bind(&session.browser_page_title_category)
        .bind(&session.terminal_username)
        .bind(&session.terminal_hostname)
        .bind(&session.terminal_directory)
        .bind(&session.terminal_project_name)
        .bind(&session.terminal_directory_renamed)
        .bind(&session.terminal_directory_category)
        .bind(&session.editor_filename)
        .bind(&session.editor_filepath)
        .bind(&session.editor_project_path)
        .bind(&session.editor_language)
        .bind(&session.editor_filename_renamed)
        .bind(&session.editor_filename_category)
        .bind(&session.tmux_window_name)
        .bind(session.tmux_pane_count)
        .bind(&session.terminal_multiplexer)
        .bind(&session.tmux_window_name_renamed)
        .bind(&session.tmux_window_name_category)
        .bind(&session.ide_project_name)
        .bind(&session.ide_file_open)
        .bind(&session.ide_workspace)
        .bind(&session.parsed_data)
        .bind(session.parsing_success)
        .bind(session.is_afk)
        .bind(session.is_idle)
        .bind(session.idle_accumulation_secs)
        .bind(session.keystroke_count)
        .bind(session.backspace_count)
        .bind(session.mouse_click_count)
        .bind(session.scroll_ticks)
        .bind(&session.workspace)
        .bind(&session.monitor)
        .bind(&session.git_repo)
        .bind(&session.git_branch)
        .bind(&session.browser_domain)
        .bind(session.productivity_score)
        .bind(id)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn get_latest_session(&self) -> Result<Option<Session>> {
        let query = format!(
            "SELECT {} FROM sessions ORDER BY start_time_ts DESC, id DESC LIMIT 1",
            SESSION_COLUMNS
        );
        let session = sqlx::query_as::<_, Session>(&query)
            .fetch_optional(&self.pool)
            .await?;
        Ok(session)
    }

    pub async fn get_recent_sessions(&self, limit: i64) -> Result<Vec<Session>> {
        let query = format!(
            "SELECT {} FROM sessions ORDER BY start_time_ts DESC, id DESC LIMIT ?1",
            SESSION_COLUMNS
        );
        let sessions = sqlx::query_as::<_, Session>(&query)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(sessions)
    }

    pub async fn get_app_usage(&self) -> Result<Vec<(String, i64)>> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT app_name, COALESCE(SUM(duration), 0) AS total_duration \
             FROM sessions \
             WHERE COALESCE(is_afk, 0) = 0 AND COALESCE(is_idle, 0) = 0 \
             GROUP BY app_name ORDER BY total_duration DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_daily_usage(&self) -> Result<Vec<(String, i64)>> {
        let today_start_ts = Self::local_day_start_ts(0);
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT app_name, COALESCE(SUM(duration), 0) AS total_duration \
             FROM sessions \
             WHERE start_time_ts >= ?1 AND COALESCE(is_afk, 0) = 0 AND COALESCE(is_idle, 0) = 0 \
             GROUP BY app_name ORDER BY total_duration DESC",
        )
        .bind(today_start_ts)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_sessions_since(&self, since_ts: i64) -> Result<Vec<Session>> {
        let query = format!(
            "SELECT {} FROM sessions \
             WHERE start_time_ts >= ?1 AND COALESCE(is_afk, 0) = 0 AND COALESCE(is_idle, 0) = 0 \
             ORDER BY start_time_ts DESC, id DESC",
            SESSION_COLUMNS
        );
        let rows = sqlx::query_as::<_, Session>(&query)
            .bind(since_ts)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    pub async fn get_daily_sessions(&self) -> Result<Vec<Session>> {
        self.get_sessions_since(Self::local_day_start_ts(0)).await
    }

    pub async fn get_weekly_sessions(&self) -> Result<Vec<Session>> {
        self.get_sessions_since(Self::local_day_start_ts(6)).await
    }

    pub async fn get_monthly_sessions(&self) -> Result<Vec<Session>> {
        self.get_sessions_since(Self::local_day_start_ts(29)).await
    }

    pub async fn get_daily_goal_minutes(&self) -> Result<i64> {
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT target_minutes FROM daily_goals ORDER BY id DESC LIMIT 1")
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(m,)| m).unwrap_or(120))
    }

    pub async fn set_daily_goal_minutes(&self, target_minutes: i64) -> Result<()> {
        sqlx::query("INSERT INTO daily_goals (target_minutes) VALUES (?1)")
            .bind(target_minutes)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn get_today_total_minutes(&self) -> Result<i64> {
        let today_start_ts = Self::local_day_start_ts(0);
        let row: (i64,) = sqlx::query_as(
            "SELECT COALESCE(SUM(duration), 0) FROM sessions \
             WHERE start_time_ts >= ?1 AND COALESCE(is_afk, 0) = 0 AND COALESCE(is_idle, 0) = 0",
        )
        .bind(today_start_ts)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0 / 60)
    }

    pub async fn get_daily_totals_last_n(&self, days: i64) -> Result<Vec<(NaiveDate, i64)>> {
        let start_ts = Self::local_day_start_ts(days.saturating_sub(1));
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT date(start_time_ts, 'unixepoch', 'localtime') AS d, COALESCE(SUM(duration), 0) \
             FROM sessions \
             WHERE start_time_ts >= ?1 AND COALESCE(is_afk, 0) = 0 AND COALESCE(is_idle, 0) = 0 \
             GROUP BY d",
        )
        .bind(start_ts)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for (date_str, secs) in rows {
            if let Ok(d) = NaiveDate::parse_from_str(&date_str, "%Y-%m-%d") {
                out.push((d, secs / 60));
            }
        }
        Ok(out)
    }

    // --- Renames & Categories ---

    pub async fn rename_app_with_category(
        &self,
        old_name: &str,
        new_name: &str,
        category: &str,
    ) -> Result<()> {
        sqlx::query("UPDATE sessions SET app_name = ?1, category = ?2 WHERE app_name = ?3")
            .bind(new_name)
            .bind(category)
            .bind(old_name)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn update_app_category(&self, app_name: &str, category: &str) -> Result<()> {
        sqlx::query("UPDATE sessions SET category = ?1 WHERE app_name = ?2")
            .bind(category)
            .bind(app_name)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn rename_browser_page_title(&self, old_title: &str, new_title: &str) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET browser_page_title_renamed = ?1 WHERE browser_page_title = ?2",
        )
        .bind(new_title)
        .bind(old_title)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn categorize_browser_page_title(&self, title: &str, category: &str) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET browser_page_title_category = ?1 WHERE browser_page_title = ?2",
        )
        .bind(category)
        .bind(title)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn rename_terminal_directory(&self, old_dir: &str, new_dir: &str) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET terminal_directory_renamed = ?1 WHERE terminal_directory = ?2",
        )
        .bind(new_dir)
        .bind(old_dir)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn categorize_terminal_directory(&self, dir: &str, category: &str) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET terminal_directory_category = ?1 WHERE terminal_directory = ?2",
        )
        .bind(category)
        .bind(dir)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn rename_editor_filename(&self, old_filename: &str, new_filename: &str) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET editor_filename_renamed = ?1 WHERE editor_filename = ?2",
        )
        .bind(new_filename)
        .bind(old_filename)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn categorize_editor_filename(&self, filename: &str, category: &str) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET editor_filename_category = ?1 WHERE editor_filename = ?2",
        )
        .bind(category)
        .bind(filename)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn rename_tmux_window_name(&self, old_name: &str, new_name: &str) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET tmux_window_name_renamed = ?1 WHERE tmux_window_name = ?2",
        )
        .bind(new_name)
        .bind(old_name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn categorize_tmux_window_name(&self, name: &str, category: &str) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET tmux_window_name_category = ?1 WHERE tmux_window_name = ?2",
        )
        .bind(category)
        .bind(name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_app_category_by_name(&self, app_name: &str) -> Result<Option<String>> {
        let category: Option<(String,)> = sqlx::query_as(
            "SELECT category FROM sessions WHERE app_name = ?1 AND category IS NOT NULL ORDER BY id DESC LIMIT 1",
        )
        .bind(app_name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(category.map(|(c,)| c))
    }

    pub async fn set_app_rename(&self, original_app_name: &str, renamed_app_name: &str) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO app_renames (original_app_name, renamed_app_name)
            VALUES (?1, ?2)
            ON CONFLICT(original_app_name) DO UPDATE SET
                renamed_app_name = excluded.renamed_app_name,
                updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
            "#,
        )
        .bind(original_app_name)
        .bind(renamed_app_name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_app_rename(&self, original_app_name: &str) -> Result<Option<String>> {
        let rename: Option<(String,)> = sqlx::query_as(
            "SELECT renamed_app_name FROM app_renames WHERE original_app_name = ?1",
        )
        .bind(original_app_name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(rename.map(|(r,)| r))
    }

    pub async fn apply_renames_and_categories(&self, session: &mut Session) -> Result<()> {
        if let Some(renamed_app_name) = self.get_app_rename(&session.app_name).await? {
            session.app_name = renamed_app_name;
        }
        if let Some(existing_cat) = self.get_app_category_by_name(&session.app_name).await? {
            session.category = Some(existing_cat);
        }

        if let Some(title) = &session.browser_page_title {
            let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT browser_page_title_renamed, browser_page_title_category \
                 FROM sessions WHERE browser_page_title = ?1 \
                 AND (browser_page_title_renamed IS NOT NULL OR browser_page_title_category IS NOT NULL) \
                 ORDER BY id DESC LIMIT 1",
            )
            .bind(title)
            .fetch_optional(&self.pool)
            .await?;
            if let Some((ren, cat)) = row {
                session.browser_page_title_renamed = ren;
                session.browser_page_title_category = cat;
            }
        }
        if let Some(dir) = &session.terminal_directory {
            let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT terminal_directory_renamed, terminal_directory_category \
                 FROM sessions WHERE terminal_directory = ?1 \
                 AND (terminal_directory_renamed IS NOT NULL OR terminal_directory_category IS NOT NULL) \
                 ORDER BY id DESC LIMIT 1",
            )
            .bind(dir)
            .fetch_optional(&self.pool)
            .await?;
            if let Some((ren, cat)) = row {
                session.terminal_directory_renamed = ren;
                session.terminal_directory_category = cat;
            }
        }
        if let Some(filename) = &session.editor_filename {
            let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT editor_filename_renamed, editor_filename_category \
                 FROM sessions WHERE editor_filename = ?1 \
                 AND (editor_filename_renamed IS NOT NULL OR editor_filename_category IS NOT NULL) \
                 ORDER BY id DESC LIMIT 1",
            )
            .bind(filename)
            .fetch_optional(&self.pool)
            .await?;
            if let Some((ren, cat)) = row {
                session.editor_filename_renamed = ren;
                session.editor_filename_category = cat;
            }
        }
        if let Some(name) = &session.tmux_window_name {
            let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT tmux_window_name_renamed, tmux_window_name_category \
                 FROM sessions WHERE tmux_window_name = ?1 \
                 AND (tmux_window_name_renamed IS NOT NULL OR tmux_window_name_category IS NOT NULL) \
                 ORDER BY id DESC LIMIT 1",
            )
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            if let Some((ren, cat)) = row {
                session.tmux_window_name_renamed = ren;
                session.tmux_window_name_category = cat;
            }
        }

        Ok(())
    }

    pub async fn fix_old_categories(&self) -> Result<()> {
        sqlx::query("UPDATE sessions SET category = ?1 WHERE category IN (?2, ?3)")
            .bind("💻 Development")
            .bind("🖥️  Terminal")
            .bind("📝 Editor")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn get_custom_categories(&self) -> Result<Vec<String>> {
        let categories: Vec<(String,)> = sqlx::query_as(
            "SELECT DISTINCT category FROM sessions WHERE category IS NOT NULL \
             AND category NOT IN (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind("💻 Development")
        .bind("🌐 Browsing")
        .bind("💬 Communication")
        .bind("🎵 Media")
        .bind("📁 Files")
        .bind("📧 Email")
        .bind("📄 Office")
        .bind("📦 Other")
        .fetch_all(&self.pool)
        .await?;
        Ok(categories.into_iter().map(|(c,)| c).collect())
    }

    pub async fn list_devices(&self) -> Result<Vec<DeviceInfo>> {
        let rows = sqlx::query_as::<_, DeviceInfo>(
            "SELECT id, name, os, created_at, last_seen_at FROM devices ORDER BY last_seen_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_sessions_in_range(
        &self,
        from_ts: i64,
        to_ts: i64,
        device_id: Option<&str>,
    ) -> Result<Vec<Session>> {
        if let Some(dev) = device_id {
            let query = format!(
                "SELECT {} FROM sessions \
                 WHERE start_time_ts >= ?1 AND start_time_ts <= ?2 AND device_id = ?3 \
                 ORDER BY start_time_ts DESC, id DESC",
                SESSION_COLUMNS
            );
            let rows = sqlx::query_as::<_, Session>(&query)
                .bind(from_ts)
                .bind(to_ts)
                .bind(dev)
                .fetch_all(&self.pool)
                .await?;
            Ok(rows)
        } else {
            let query = format!(
                "SELECT {} FROM sessions \
                 WHERE start_time_ts >= ?1 AND start_time_ts <= ?2 \
                 ORDER BY start_time_ts DESC, id DESC",
                SESSION_COLUMNS
            );
            let rows = sqlx::query_as::<_, Session>(&query)
                .bind(from_ts)
                .bind(to_ts)
                .fetch_all(&self.pool)
                .await?;
            Ok(rows)
        }
    }

    pub async fn list_rules(&self) -> Result<Vec<Rule>> {
        let rows = sqlx::query_as::<_, Rule>(
            "SELECT id, name, priority, match_field, match_pattern, is_regex, \
             category, project_override, productivity_score, is_excluded \
             FROM rules ORDER BY priority DESC, id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn create_rule(&self, rule: &Rule) -> Result<i64> {
        let res = sqlx::query(
            "INSERT INTO rules (name, priority, match_field, match_pattern, is_regex, \
             category, project_override, productivity_score, is_excluded) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )
        .bind(&rule.name)
        .bind(rule.priority)
        .bind(&rule.match_field)
        .bind(&rule.match_pattern)
        .bind(rule.is_regex)
        .bind(&rule.category)
        .bind(&rule.project_override)
        .bind(rule.productivity_score)
        .bind(rule.is_excluded)
        .execute(&self.pool)
        .await?;
        Ok(res.last_insert_rowid())
    }

    pub async fn delete_rule(&self, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM rules WHERE id = ?1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Retroactively re-apply all user rules to stored sessions. Returns number of updated rows.
    pub async fn apply_rules_to_all_sessions(&self) -> Result<u64> {
        let rules = self.list_rules().await?;
        let query = format!("SELECT {} FROM sessions", SESSION_COLUMNS);
        let sessions = sqlx::query_as::<_, Session>(&query)
            .fetch_all(&self.pool)
            .await?;

        let mut updated = 0u64;
        for mut sess in sessions {
            let orig_cat = sess.category.clone();
            let orig_proj = sess.terminal_project_name.clone();
            let orig_score = sess.productivity_score;

            let _excluded = rules::apply_rules_to_session(&rules, &mut sess);
            if sess.category != orig_cat
                || sess.terminal_project_name != orig_proj
                || sess.productivity_score != orig_score
            {
                if let Some(id) = sess.id {
                    sqlx::query(
                        "UPDATE sessions SET category = ?1, terminal_project_name = ?2, \
                         productivity_score = ?3 WHERE id = ?4",
                    )
                    .bind(&sess.category)
                    .bind(&sess.terminal_project_name)
                    .bind(sess.productivity_score)
                    .bind(id)
                    .execute(&self.pool)
                    .await?;
                    updated += 1;
                }
            }
        }
        Ok(updated)
    }

    /// Enrich the latest active browser session with exact URL/domain from the browser extension.
    pub async fn update_latest_browser_context(
        &self,
        url: &str,
        domain: Option<&str>,
        title: Option<&str>,
    ) -> Result<()> {
        if let Some(latest) = self.get_latest_session().await? {
            if let Some(id) = latest.id {
                sqlx::query(
                    "UPDATE sessions SET browser_url = ?1, \
                     browser_domain = COALESCE(?2, browser_domain), \
                     browser_page_title = COALESCE(?3, browser_page_title) \
                     WHERE id = ?4",
                )
                .bind(url)
                .bind(domain)
                .bind(title)
                .bind(id)
                .execute(&self.pool)
                .await?;
            }
        }
        Ok(())
    }

    /// Fetch sessions that have not yet been synced to a remote hub.
    pub async fn get_unsynced_sessions(&self, limit: i64) -> Result<Vec<Session>> {
        let query = format!(
            "SELECT {} FROM sessions WHERE synced_at IS NULL AND event_id IS NOT NULL \
             ORDER BY start_time_ts ASC, id ASC LIMIT ?1",
            SESSION_COLUMNS
        );
        let rows = sqlx::query_as::<_, Session>(&query)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Mark a batch of sessions as synced by their `event_id`.
    pub async fn mark_sessions_synced(&self, event_ids: &[String], synced_at: i64) -> Result<()> {
        for eid in event_ids {
            sqlx::query("UPDATE sessions SET synced_at = ?1 WHERE event_id = ?2")
                .bind(synced_at)
                .bind(eid)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    /// Idempotently upsert a session received from a remote device (Windows, Android, etc.).
    pub async fn upsert_synced_session(&self, session: &Session) -> Result<()> {
        let event_id = session
            .event_id
            .clone()
            .unwrap_or_else(|| Uuid::now_v7().to_string());
        let start_time_ts = session.start_time.timestamp();
        let now_ts = chrono::Utc::now().timestamp();

        sqlx::query(
            r#"
            INSERT INTO sessions (
                event_id, device_id, app_name, window_name, start_time, start_time_ts, duration, category,
                browser_url, browser_page_title, browser_notification_count,
                browser_page_title_renamed, browser_page_title_category,
                terminal_username, terminal_hostname, terminal_directory, terminal_project_name,
                terminal_directory_renamed, terminal_directory_category,
                editor_filename, editor_filepath, editor_project_path, editor_language,
                editor_filename_renamed, editor_filename_category,
                tmux_window_name, tmux_pane_count, terminal_multiplexer,
                tmux_window_name_renamed, tmux_window_name_category,
                ide_project_name, ide_file_open, ide_workspace,
                parsed_data, parsing_success, is_afk, is_idle, idle_accumulation_secs,
                keystroke_count, backspace_count, mouse_click_count, scroll_ticks, synced_at,
                workspace, monitor, git_repo, git_branch, browser_domain, productivity_score
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17, ?18, ?19,
                ?20, ?21, ?22, ?23, ?24, ?25,
                ?26, ?27, ?28, ?29, ?30,
                ?31, ?32, ?33,
                ?34, ?35, ?36, ?37, ?38,
                ?39, ?40, ?41, ?42, ?43,
                ?44, ?45, ?46, ?47, ?48, ?49
            )
            ON CONFLICT(event_id) DO UPDATE SET
                duration = MAX(sessions.duration, excluded.duration),
                window_name = COALESCE(excluded.window_name, sessions.window_name),
                category = COALESCE(excluded.category, sessions.category),
                browser_url = COALESCE(excluded.browser_url, sessions.browser_url),
                browser_domain = COALESCE(excluded.browser_domain, sessions.browser_domain),
                git_repo = COALESCE(excluded.git_repo, sessions.git_repo),
                git_branch = COALESCE(excluded.git_branch, sessions.git_branch),
                is_afk = excluded.is_afk,
                is_idle = excluded.is_idle,
                idle_accumulation_secs = MAX(COALESCE(sessions.idle_accumulation_secs, 0), COALESCE(excluded.idle_accumulation_secs, 0)),
                keystroke_count = MAX(COALESCE(sessions.keystroke_count, 0), COALESCE(excluded.keystroke_count, 0)),
                backspace_count = MAX(COALESCE(sessions.backspace_count, 0), COALESCE(excluded.backspace_count, 0)),
                mouse_click_count = MAX(COALESCE(sessions.mouse_click_count, 0), COALESCE(excluded.mouse_click_count, 0)),
                scroll_ticks = MAX(COALESCE(sessions.scroll_ticks, 0), COALESCE(excluded.scroll_ticks, 0)),
                productivity_score = excluded.productivity_score,
                synced_at = excluded.synced_at
            "#,
        )
        .bind(&event_id)
        .bind(&session.device_id)
        .bind(&session.app_name)
        .bind(&session.window_name)
        .bind(session.start_time)
        .bind(start_time_ts)
        .bind(session.duration)
        .bind(&session.category)
        .bind(&session.browser_url)
        .bind(&session.browser_page_title)
        .bind(session.browser_notification_count)
        .bind(&session.browser_page_title_renamed)
        .bind(&session.browser_page_title_category)
        .bind(&session.terminal_username)
        .bind(&session.terminal_hostname)
        .bind(&session.terminal_directory)
        .bind(&session.terminal_project_name)
        .bind(&session.terminal_directory_renamed)
        .bind(&session.terminal_directory_category)
        .bind(&session.editor_filename)
        .bind(&session.editor_filepath)
        .bind(&session.editor_project_path)
        .bind(&session.editor_language)
        .bind(&session.editor_filename_renamed)
        .bind(&session.editor_filename_category)
        .bind(&session.tmux_window_name)
        .bind(session.tmux_pane_count)
        .bind(&session.terminal_multiplexer)
        .bind(&session.tmux_window_name_renamed)
        .bind(&session.tmux_window_name_category)
        .bind(&session.ide_project_name)
        .bind(&session.ide_file_open)
        .bind(&session.ide_workspace)
        .bind(&session.parsed_data)
        .bind(session.parsing_success)
        .bind(session.is_afk)
        .bind(session.is_idle)
        .bind(session.idle_accumulation_secs)
        .bind(session.keystroke_count)
        .bind(session.backspace_count)
        .bind(session.mouse_click_count)
        .bind(session.scroll_ticks)
        .bind(now_ts)
        .bind(&session.workspace)
        .bind(&session.monitor)
        .bind(&session.git_repo)
        .bind(&session.git_branch)
        .bind(&session.browser_domain)
        .bind(session.productivity_score)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    fn local_day_start_ts(days_ago: i64) -> i64 {
        let now = Local::now();
        let target_date = now.date_naive() - chrono::Duration::days(days_ago);
        target_date
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .earliest()
            .unwrap_or(now)
            .timestamp()
    }
}
