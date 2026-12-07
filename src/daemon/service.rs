//! Event-driven background tracking daemon.
//!
//! - Uses Hyprland's native Unix socket on Hyprland (zero subprocesses, ~0% idle CPU).
//! - Falls back to a lightweight 1s poller on other compositors/OSes.
//! - Uses lock-free `evdev` (Linux) or `rdev` (macOS/Windows) for input & idle metrics.
//! - Listens to `systemd-logind` `PrepareForSleep` so suspend never inflates sessions.
//! - Heartbeat-flushes the active session to SQLite every 30 seconds.

use anyhow::Result;
use chrono::{DateTime, Local};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::config::settings::Settings;
use crate::database::connection::Database;
use crate::models::session::Session;
use crate::parser;
use crate::rules;
use crate::tracker::context;
use crate::tracker::hyprland::{self, ActiveWindow};
use crate::tracker::input::{self, InputMetrics};
use crate::tracker::monitor::AppMonitor;
use crate::tracker::power::{self, PowerEvent};

const AFK_THRESHOLD_SECS: i64 = 300; // 5 minutes
const IDLE_THRESHOLD_SECS: i64 = 600; // 10 minutes
const HEARTBEAT_INTERVAL_SECS: u64 = 30;

pub struct Daemon {
    database: Database,
    device_id: String,
    monitor: AppMonitor,
    input: Arc<InputMetrics>,
    current_app: String,
    current_window: Option<String>,
    current_session: Option<Session>,
    last_recorded_idle_secs: i64,
    is_suspended: bool,
}

impl Daemon {
    pub fn new(database: Database, settings: &Settings) -> Self {
        Self {
            database,
            device_id: settings.device_id.clone(),
            monitor: AppMonitor::new(),
            input: InputMetrics::new(),
            current_app: String::new(),
            current_window: None,
            current_session: None,
            last_recorded_idle_secs: 0,
            is_suspended: false,
        }
    }

    pub async fn run(&mut self) -> Result<()> {
        log::info!("Starting event-driven hustle_daemon...");

        // Start lock-free input & idle monitor
        input::spawn_input_monitor(Arc::clone(&self.input));

        // Start power / suspend listener
        let (power_tx, mut power_rx) = mpsc::channel::<PowerEvent>(8);
        power::spawn_power_listener(power_tx);

        // Start window focus event source
        let (win_tx, mut win_rx) = mpsc::channel::<ActiveWindow>(64);
        if hyprland::is_hyprland() {
            log::info!("Using native Hyprland Unix socket IPC (event-driven, zero polling)");
            hyprland::spawn_event_listener(win_tx);
        } else {
            log::info!("Using fallback 1s window poller");
            Self::spawn_fallback_poller(win_tx);
        }

        let mut afk_tick = tokio::time::interval(Duration::from_secs(1));
        afk_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut heartbeat_tick = tokio::time::interval(Duration::from_secs(HEARTBEAT_INTERVAL_SECS));
        heartbeat_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let shutdown = shutdown_signal();
        tokio::pin!(shutdown);

        loop {
            tokio::select! {
                _ = &mut shutdown => {
                    log::info!("Shutdown signal received; flushing active session...");
                    break;
                }

                Some(win) = win_rx.recv() => {
                    if !self.is_suspended {
                        self.handle_window_event(win).await?;
                    }
                }

                Some(power_ev) = power_rx.recv() => {
                    self.handle_power_event(power_ev).await?;
                }

                _ = afk_tick.tick() => {
                    if !self.is_suspended {
                        self.handle_afk_tick().await?;
                    }
                }

                _ = heartbeat_tick.tick() => {
                    if !self.is_suspended {
                        self.heartbeat_flush().await;
                    }
                }
            }
        }

        self.finalize_current_session().await;
        Ok(())
    }

    fn spawn_fallback_poller(tx: mpsc::Sender<ActiveWindow>) {
        tokio::spawn(async move {
            let monitor = AppMonitor::new();
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last: Option<(String, Option<String>)> = None;

            loop {
                interval.tick().await;
                if let Ok((app, win)) = monitor.get_active_window_info_async().await {
                    let changed = match &last {
                        Some((prev_app, prev_win)) => prev_app != &app || prev_win != &win,
                        None => true,
                    };
                    if changed {
                        last = Some((app.clone(), win.clone()));
                        let ev = ActiveWindow {
                            app_name: app,
                            window_title: win,
                            pid: None,
                            workspace: None,
                            monitor: None,
                        };
                        if tx.send(ev).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }

    async fn handle_window_event(&mut self, win: ActiveWindow) -> Result<()> {
        let app_name = self.monitor.fix_app_name(win.app_name);
        let window_title = win.window_title;

        // Window focus/title change means user is active
        self.input.touch();

        if app_name == self.current_app && window_title == self.current_window {
            return Ok(());
        }

        log::info!(
            "Window change: '{}' ({:?}) -> '{}' ({:?})",
            self.current_app,
            self.current_window,
            app_name,
            window_title
        );

        let dev_ctx = win
            .pid
            .map(context::inspect_pid_context)
            .unwrap_or_default();

        self.switch_session(
            app_name,
            window_title,
            false,
            win.workspace,
            win.monitor,
            dev_ctx,
        )
        .await
    }

    async fn handle_power_event(&mut self, ev: PowerEvent) -> Result<()> {
        match ev {
            PowerEvent::Suspending | PowerEvent::Locked => {
                log::info!("System {:?} — finalizing current session and pausing tracking", ev);
                self.is_suspended = true;
                self.finalize_current_session().await;
                self.current_app.clear();
                self.current_window = None;
            }
            PowerEvent::Resumed | PowerEvent::Unlocked => {
                log::info!("System {:?} — resuming active window tracking", ev);
                self.is_suspended = false;
                self.input.touch();
                self.last_recorded_idle_secs = 0;

                if hyprland::is_hyprland() {
                    if let Ok(win) = hyprland::query_active_window().await {
                        self.handle_window_event(win).await?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn handle_afk_tick(&mut self) -> Result<()> {
        let idle_secs = self.input.idle_secs();
        let is_currently_afk = idle_secs >= AFK_THRESHOLD_SECS;
        let is_currently_idle = idle_secs >= IDLE_THRESHOLD_SECS;

        let Some(ref mut session) = self.current_session else {
            return Ok(());
        };

        // Accumulate idle time in current session before full IDLE threshold
        if idle_secs > self.last_recorded_idle_secs
            && idle_secs < IDLE_THRESHOLD_SECS
            && !session.is_idle.unwrap_or(false)
        {
            let delta = idle_secs - self.last_recorded_idle_secs;
            session.idle_accumulation_secs =
                Some(session.idle_accumulation_secs.unwrap_or(0) + delta);
        }
        self.last_recorded_idle_secs = idle_secs;

        let was_afk = session.is_afk.unwrap_or(false);
        let was_idle = session.is_idle.unwrap_or(false);

        if is_currently_idle && !was_idle {
            session.is_idle = Some(true);
            log::info!(
                "Session marked IDLE after {:.1}m inactivity: {}",
                idle_secs as f64 / 60.0,
                session.app_name
            );
        }

        if was_afk != is_currently_afk {
            if is_currently_afk {
                self.switch_session(
                    "AFK".to_string(),
                    Some("Away from keyboard".to_string()),
                    true,
                    None,
                    None,
                    context::DevContext::default(),
                )
                .await?;
            } else {
                // Returning from AFK: query active window immediately
                if hyprland::is_hyprland() {
                    if let Ok(w) = hyprland::query_active_window().await {
                        let app = self.monitor.fix_app_name(w.app_name);
                        let dev_ctx = w.pid.map(context::inspect_pid_context).unwrap_or_default();
                        self.switch_session(app, w.window_title, false, w.workspace, w.monitor, dev_ctx).await?;
                    } else {
                        self.switch_session("Unknown".to_string(), None, false, None, None, context::DevContext::default()).await?;
                    }
                } else {
                    let (app, win) = self
                        .monitor
                        .get_active_window_info_async()
                        .await
                        .unwrap_or_else(|_| ("Unknown".to_string(), None));
                    self.switch_session(app, win, false, None, None, context::DevContext::default()).await?;
                }
            }
        }

        Ok(())
    }

    async fn switch_session(
        &mut self,
        new_app: String,
        window_name: Option<String>,
        is_afk: bool,
        workspace: Option<String>,
        monitor: Option<String>,
        dev_ctx: context::DevContext,
    ) -> Result<()> {
        self.finalize_current_session().await;

        let start_time = Local::now();
        let category = Self::categorize_app(&new_app).to_string();
        let mut session = self.build_session(
            new_app.clone(),
            window_name.clone(),
            start_time,
            category,
            is_afk,
            workspace,
            monitor,
            dev_ctx,
        );

        if let Err(e) = self.database.apply_renames_and_categories(&mut session).await {
            log::warn!("Failed to apply renames/categories: {}", e);
        }

        // Apply user rules (category, project override, productivity score, privacy exclusion)
        if let Ok(user_rules) = self.database.list_rules().await {
            let excluded = rules::apply_rules_to_session(&user_rules, &mut session);
            if excluded {
                session.window_name = Some("[Redacted]".to_string());
                session.browser_url = None;
                session.browser_page_title = None;
                session.browser_domain = None;
                session.editor_filename = None;
                session.editor_filepath = None;
                session.category = Some("🔒 Private".to_string());
            }
        }

        // Insert immediately so the read-only TUI/Web UI can see the live session
        match self.database.insert_session(&session).await {
            Ok(id) => session.id = Some(id),
            Err(e) => log::error!("Failed to insert new session: {}", e),
        }

        self.current_session = Some(session);
        self.current_app = new_app;
        self.current_window = window_name;
        self.last_recorded_idle_secs = 0;

        Ok(())
    }

    async fn heartbeat_flush(&mut self) {
        self.flush_input_into_current();
        if let Some(ref mut session) = self.current_session {
            session.duration = Local::now()
                .signed_duration_since(session.start_time)
                .num_seconds()
                .max(0);
            if let Err(e) = Self::persist_session(&self.database, session).await {
                log::error!("Heartbeat flush failed: {}", e);
            }
        }
    }

    async fn finalize_current_session(&mut self) {
        self.flush_input_into_current();
        if let Some(mut session) = self.current_session.take() {
            session.duration = Local::now()
                .signed_duration_since(session.start_time)
                .num_seconds()
                .max(0);

            if session.is_afk.unwrap_or(false) && session.duration >= IDLE_THRESHOLD_SECS {
                session.is_idle = Some(true);
            }

            if let Err(e) = Self::persist_session(&self.database, &mut session).await {
                log::error!("Failed to finalize session '{}': {}", session.app_name, e);
            } else {
                log::debug!("Saved session: {} ({}s)", session.app_name, session.duration);
            }
        }
    }

    async fn persist_session(database: &Database, session: &mut Session) -> Result<()> {
        if session.id.is_some() {
            database.update_session(session).await
        } else {
            let id = database.insert_session(session).await?;
            session.id = Some(id);
            Ok(())
        }
    }

    fn flush_input_into_current(&mut self) {
        let snap = self.input.take_snapshot();
        if let Some(ref mut session) = self.current_session {
            session.keystroke_count = Some(session.keystroke_count.unwrap_or(0) + snap.keystrokes);
            session.backspace_count = Some(session.backspace_count.unwrap_or(0) + snap.backspaces);
            session.mouse_click_count =
                Some(session.mouse_click_count.unwrap_or(0) + snap.mouse_clicks);
            session.scroll_ticks = Some(session.scroll_ticks.unwrap_or(0) + snap.scroll_ticks);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_session(
        &self,
        app_name: String,
        window_name: Option<String>,
        start_time: DateTime<Local>,
        category: String,
        is_afk: bool,
        workspace: Option<String>,
        monitor: Option<String>,
        dev_ctx: context::DevContext,
    ) -> Session {
        let parsed = if let Some(ref win_name) = window_name {
            parser::parse_window_name(&app_name, win_name)
        } else {
            parser::ParsedSessionData::default()
        };

        let parsed_json = serde_json::to_value(&parsed).ok();
        let browser_domain = context::extract_browser_domain(
            parsed.browser_url.as_deref(),
            window_name.as_deref(),
        );
        let terminal_directory = parsed.terminal_directory.or(dev_ctx.cwd);
        let terminal_project_name = parsed
            .terminal_project_name
            .or_else(|| dev_ctx.git_repo.clone());
        let default_score =
            rules::default_productivity_score(Some(&category), browser_domain.as_deref());

        Session {
            id: None,
            event_id: Some(Uuid::now_v7().to_string()),
            device_id: Some(self.device_id.clone()),
            app_name,
            window_name,
            start_time,
            duration: 0,
            category: Some(category),
            browser_url: parsed.browser_url,
            browser_page_title: parsed.browser_page_title,
            browser_notification_count: parsed.browser_notification_count,
            browser_page_title_renamed: None,
            browser_page_title_category: None,
            terminal_username: parsed.terminal_username,
            terminal_hostname: parsed.terminal_hostname,
            terminal_directory,
            terminal_project_name,
            terminal_directory_renamed: None,
            terminal_directory_category: None,
            editor_filename: parsed.editor_filename,
            editor_filepath: parsed.editor_filepath,
            editor_project_path: parsed.editor_project_path,
            editor_language: parsed.editor_language,
            editor_filename_renamed: None,
            editor_filename_category: None,
            tmux_window_name: parsed.tmux_window_name,
            tmux_pane_count: parsed.tmux_pane_count,
            terminal_multiplexer: parsed.terminal_multiplexer,
            tmux_window_name_renamed: None,
            tmux_window_name_category: None,
            ide_project_name: parsed.ide_project_name,
            ide_file_open: parsed.ide_file_open,
            ide_workspace: parsed.ide_workspace,
            parsed_data: parsed_json,
            parsing_success: Some(parsed.parsing_success),
            is_afk: Some(is_afk),
            is_idle: Some(false),
            idle_accumulation_secs: Some(0),
            keystroke_count: Some(0),
            backspace_count: Some(0),
            mouse_click_count: Some(0),
            scroll_ticks: Some(0),
            synced_at: None,
            workspace,
            monitor,
            git_repo: dev_ctx.git_repo,
            git_branch: dev_ctx.git_branch,
            browser_domain,
            productivity_score: Some(default_score),
        }
    }

    pub fn categorize_app(app: &str) -> &'static str {
        let app_lower = app.to_lowercase();
        if app_lower.contains("code")
            || app_lower.contains("vim")
            || app_lower.contains("nvim")
            || app_lower.contains("terminal")
            || app_lower.contains("alacritty")
            || app_lower.contains("kitty")
            || app_lower.contains("ghostty")
            || app_lower.contains("foot")
            || app_lower.contains("wezterm")
            || app_lower.contains("rust")
            || app_lower.contains("cargo")
            || app_lower.contains("editor")
            || app_lower.contains("vscode")
            || app_lower.contains("vscodium")
            || app_lower.contains("zed")
            || app_lower.contains("emacs")
            || app_lower.contains("sublime")
            || app_lower.contains("console")
            || app_lower.contains("iterm")
        {
            "💻 Development"
        } else if app_lower.contains("browser")
            || app_lower.contains("chrome")
            || app_lower.contains("firefox")
            || app_lower.contains("brave")
            || app_lower.contains("edge")
            || app_lower.contains("chromium")
            || app_lower.contains("zen")
            || app_lower.contains("vivaldi")
        {
            "🌐 Browsing"
        } else if app_lower.contains("slack")
            || app_lower.contains("zoom")
            || app_lower.contains("teams")
            || app_lower.contains("discord")
            || app_lower.contains("telegram")
            || app_lower.contains("chat")
            || app_lower.contains("signal")
            || app_lower.contains("element")
            || app_lower.contains("video-call")
            || app_lower.contains("skype")
            || app_lower.contains("jitsi")
        {
            "💬 Communication"
        } else if app_lower.contains("spotify")
            || app_lower.contains("vlc")
            || app_lower.contains("mpv")
            || app_lower.contains("music")
            || app_lower.contains("media")
            || app_lower.contains("rhythmbox")
            || app_lower.contains("audacious")
            || app_lower.contains("clementine")
        {
            "🎵 Media"
        } else if app_lower.contains("nautilus")
            || app_lower.contains("files")
            || app_lower.contains("dolphin")
            || app_lower.contains("file-manager")
            || app_lower.contains("thunar")
            || app_lower.contains("nemo")
        {
            "📁 Files"
        } else if app_lower.contains("thunderbird")
            || app_lower.contains("evolution")
            || app_lower.contains("geary")
            || app_lower.contains("email")
        {
            "📧 Email"
        } else if app_lower.contains("libreoffice") || app_lower.contains("soffice") {
            "📄 Office"
        } else {
            "📦 Other"
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
