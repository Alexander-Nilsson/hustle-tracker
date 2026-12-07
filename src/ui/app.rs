//! Read-only Ratatui dashboard viewer.
//!
//! All activity tracking is performed exclusively by `hustle_daemon`.
//! This UI reads from the shared SQLite (WAL) database and allows inspecting
//! stats, renaming apps, managing categories, searching, and exporting CSV.

use anyhow::Result;
use chrono::{DateTime, Local};
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::style::Color;
use ratatui::{Frame, Terminal};
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::config::settings::Settings;
use crate::daemon::lock;
use crate::database::connection::Database;
use crate::models::session::Session;
use crate::ui::commands::{self, CommandContext};
use crate::ui::hierarchical::HierarchicalDisplayItem;

#[derive(Debug, Clone, PartialEq)]
pub enum ViewMode {
    Daily,
    Weekly,
    Monthly,
}

#[derive(Debug, Clone)]
pub enum InputAction {
    RenameApp { old_name: String },
    CreateCategory { app_name: String },
    Search,
}

#[derive(Debug, Clone)]
pub enum AppState {
    Dashboard { view_mode: ViewMode },
    ViewingLogs,
    SelectingApp { selected_index: usize, selected_unique_id: String },
    SelectingCategory { selected_index: usize, selected_unique_id: String, scroll_offset: usize },
    CategoryMenu { unique_id: String, selected_index: usize, scroll_offset: usize },
    Input { prompt: String, buffer: String, action: InputAction },
    CommandsPopup,
    HistoryPopup { view_mode: ViewMode, scroll_position: usize },
    BreakdownDashboard { view_mode: ViewMode, selected_panel: usize, panel_scrolls: [usize; 5] },
}

pub struct App {
    pub state: AppState,
    database: Database,
    lock_path: PathBuf,
    pub daemon_pid: Option<u32>,
    pub latest_session: Option<Session>,
    history: Vec<Session>,
    pub current_history: Vec<Session>,
    pub usage: Vec<(String, i64)>,
    pub daily_usage: Vec<HierarchicalDisplayItem>,
    pub weekly_usage: Vec<HierarchicalDisplayItem>,
    pub monthly_usage: Vec<HierarchicalDisplayItem>,
    pub flat_daily_usage: Vec<(String, i64)>,
    pub current_view_mode: ViewMode,
    pub logs: Vec<String>,
    pub manual_app_name: Option<String>,
    pub current_app: String,
    pub current_session: Option<Session>,
    pub search_filter: Option<String>,
    pub goal_minutes: i64,
    pub today_minutes: i64,
    pub streak_days: i64,
    pub last_input: Arc<Mutex<DateTime<Local>>>,
    pub browser_breakdown: Vec<(String, i64)>,
    pub project_breakdown: Vec<(String, i64)>,
    pub file_breakdown: Vec<(String, String, i64)>,
    pub terminal_breakdown: Vec<(String, i64)>,
    pub category_breakdown: Vec<(String, i64)>,
    pub categories: Vec<String>,
}

impl App {
    pub fn new(database: Database, settings: &Settings) -> Self {
        let daemon_pid = lock::read_running_pid(&settings.lock_path);
        Self {
            state: AppState::Dashboard { view_mode: ViewMode::Daily },
            database,
            lock_path: settings.lock_path.clone(),
            daemon_pid,
            latest_session: None,
            history: vec![],
            current_history: vec![],
            usage: vec![],
            daily_usage: vec![],
            weekly_usage: vec![],
            monthly_usage: vec![],
            flat_daily_usage: vec![],
            current_view_mode: ViewMode::Daily,
            logs: vec![],
            manual_app_name: None,
            current_app: "—".to_string(),
            current_session: None,
            search_filter: None,
            goal_minutes: 120,
            today_minutes: 0,
            streak_days: 0,
            last_input: Arc::new(Mutex::new(Local::now())),
            browser_breakdown: vec![],
            project_breakdown: vec![],
            file_breakdown: vec![],
            terminal_breakdown: vec![],
            category_breakdown: vec![],
            categories: vec![],
        }
    }

    pub async fn run(&mut self) -> Result<()> {
        log::info!("Starting read-only TUI dashboard...");

        let shutdown_flag = Arc::new(AtomicBool::new(false));
        signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&shutdown_flag))?;
        signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&shutdown_flag))?;

        let _ = self.database.fix_old_categories().await;
        let _ = self.refresh_categories().await;
        self.refresh_all_data().await?;

        if let Err(e) = enable_raw_mode() {
            return Err(anyhow::anyhow!("Terminal raw mode not supported: {}", e));
        }
        let mut stdout = io::stdout();
        if let Err(e) = execute!(stdout, EnterAlternateScreen, EnableMouseCapture) {
            let _ = disable_raw_mode();
            return Err(anyhow::anyhow!("Failed to setup terminal: {}", e));
        }
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;

        let mut last_refresh = Instant::now();
        let refresh_interval = Duration::from_secs(2);

        loop {
            terminal.draw(|f| self.draw(f))?;

            if shutdown_flag.load(Ordering::Relaxed) {
                break;
            }

            if last_refresh.elapsed() >= refresh_interval {
                let _ = self.refresh_all_data().await;
                last_refresh = Instant::now();
            }

            if event::poll(Duration::from_millis(100))?
                && let Event::Key(key) = event::read()?
            {
                if key.kind != KeyEventKind::Press {
                    continue;
                }

                let mut should_break = false;
                match &mut self.state {
                    AppState::Dashboard { view_mode } => match key.code {
                        KeyCode::Char('q') => should_break = true,
                        KeyCode::Char('r') => {
                            self.refresh_all_data().await?;
                            last_refresh = Instant::now();
                        }
                        KeyCode::Char('e') => self.export_history_csv(),
                        KeyCode::Char('l') => self.state = AppState::ViewingLogs,
                        KeyCode::Char('a') => self.start_app_selection(),
                        KeyCode::Char('c') => self.start_category_selection(),
                        KeyCode::Char('h') | KeyCode::Char('s') => {
                            self.state = AppState::HistoryPopup {
                                view_mode: view_mode.clone(),
                                scroll_position: 0,
                            };
                        }
                        KeyCode::Char('/') => {
                            self.state = AppState::Input {
                                prompt: "Search".to_string(),
                                buffer: String::new(),
                                action: InputAction::Search,
                            };
                        }
                        KeyCode::Char('b') => {
                            let vm = view_mode.clone();
                            self.load_breakdown_data_from_history();
                            self.state = AppState::BreakdownDashboard {
                                view_mode: vm,
                                selected_panel: 0,
                                panel_scrolls: [0; 5],
                            };
                        }
                        KeyCode::Char('d') => {
                            *view_mode = ViewMode::Daily;
                            self.current_view_mode = ViewMode::Daily;
                            self.refresh_all_data().await?;
                        }
                        KeyCode::Char('w') => {
                            *view_mode = ViewMode::Weekly;
                            self.current_view_mode = ViewMode::Weekly;
                            self.refresh_all_data().await?;
                        }
                        KeyCode::Char('m') => {
                            *view_mode = ViewMode::Monthly;
                            self.current_view_mode = ViewMode::Monthly;
                            self.refresh_all_data().await?;
                        }
                        KeyCode::Tab => {
                            let new_mode = match view_mode {
                                ViewMode::Daily => ViewMode::Weekly,
                                ViewMode::Weekly => ViewMode::Monthly,
                                ViewMode::Monthly => ViewMode::Daily,
                            };
                            *view_mode = new_mode.clone();
                            self.current_view_mode = new_mode;
                            self.refresh_all_data().await?;
                        }
                        KeyCode::Char('?') | KeyCode::Char('C') => {
                            self.state = AppState::CommandsPopup;
                        }
                        _ => {}
                    },
                    AppState::ViewingLogs => {
                        if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                            self.state = AppState::Dashboard {
                                view_mode: self.current_view_mode.clone(),
                            };
                        }
                    }
                    AppState::SelectingApp {
                        selected_index,
                        selected_unique_id,
                    } => match key.code {
                        KeyCode::Esc => {
                            self.state = AppState::Dashboard {
                                view_mode: self.current_view_mode.clone(),
                            };
                        }
                        KeyCode::Up => {
                            if *selected_index > 0 {
                                *selected_index -= 1;
                                *selected_unique_id =
                                    self.daily_usage[*selected_index].unique_id.clone();
                            }
                        }
                        KeyCode::Down => {
                            if *selected_index < self.daily_usage.len().saturating_sub(1) {
                                *selected_index += 1;
                                *selected_unique_id =
                                    self.daily_usage[*selected_index].unique_id.clone();
                            }
                        }
                        KeyCode::Enter => {
                            let unique_id = selected_unique_id.clone();
                            self.start_rename_app(unique_id);
                        }
                        _ => {}
                    },
                    AppState::SelectingCategory {
                        selected_index,
                        selected_unique_id,
                        scroll_offset,
                    } => match key.code {
                        KeyCode::Esc => {
                            self.state = AppState::Dashboard {
                                view_mode: self.current_view_mode.clone(),
                            };
                        }
                        KeyCode::Up => {
                            if *selected_index > 0 {
                                *selected_index -= 1;
                                *selected_unique_id =
                                    self.daily_usage[*selected_index].unique_id.clone();
                                if *selected_index < *scroll_offset {
                                    *scroll_offset = *selected_index;
                                }
                            }
                        }
                        KeyCode::Down => {
                            if *selected_index < self.daily_usage.len().saturating_sub(1) {
                                *selected_index += 1;
                                *selected_unique_id =
                                    self.daily_usage[*selected_index].unique_id.clone();
                                if *selected_index >= *scroll_offset + 10 {
                                    *scroll_offset = *selected_index - 9;
                                }
                            }
                        }
                        KeyCode::Enter => {
                            let unique_id = selected_unique_id.clone();
                            self.start_category_menu(unique_id);
                        }
                        _ => {}
                    },
                    AppState::CategoryMenu {
                        unique_id,
                        selected_index,
                        scroll_offset,
                    } => {
                        let categories = self.categories.clone();
                        match key.code {
                            KeyCode::Esc => {
                                let uid = unique_id.clone();
                                self.state = AppState::SelectingCategory {
                                    selected_index: self
                                        .daily_usage
                                        .iter()
                                        .position(|item| item.unique_id == uid)
                                        .unwrap_or(0),
                                    selected_unique_id: uid,
                                    scroll_offset: 0,
                                };
                            }
                            KeyCode::Up => {
                                if *selected_index > 0 {
                                    *selected_index -= 1;
                                    if *selected_index < *scroll_offset {
                                        *scroll_offset = *selected_index;
                                    }
                                }
                            }
                            KeyCode::Down => {
                                if *selected_index < categories.len().saturating_sub(1) {
                                    *selected_index += 1;
                                    if *selected_index >= *scroll_offset + 10 {
                                        *scroll_offset = *selected_index - 9;
                                    }
                                }
                            }
                            KeyCode::Enter => {
                                let app_name = unique_id.clone();
                                let category = categories[*selected_index].clone();
                                self.handle_category_selection(app_name, category).await?;
                            }
                            _ => {}
                        }
                    }
                    AppState::Input { buffer, .. } => match key.code {
                        KeyCode::Esc => {
                            self.state = AppState::Dashboard {
                                view_mode: self.current_view_mode.clone(),
                            };
                        }
                        KeyCode::Enter => {
                            self.handle_input().await?;
                        }
                        KeyCode::Char(c) => buffer.push(c),
                        KeyCode::Backspace => {
                            buffer.pop();
                        }
                        _ => {}
                    },
                    AppState::CommandsPopup => {
                        if matches!(
                            key.code,
                            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::Char('C')
                        ) {
                            self.state = AppState::Dashboard {
                                view_mode: self.current_view_mode.clone(),
                            };
                        }
                    }
                    AppState::HistoryPopup {
                        view_mode,
                        scroll_position,
                    } => match key.code {
                        KeyCode::Esc => {
                            self.state = AppState::Dashboard {
                                view_mode: view_mode.clone(),
                            };
                        }
                        KeyCode::Char('q') => should_break = true,
                        KeyCode::Up => {
                            if *scroll_position > 0 {
                                *scroll_position -= 1;
                            }
                        }
                        KeyCode::Down => {
                            let max_scroll = self.current_history.len().saturating_sub(1);
                            if *scroll_position < max_scroll {
                                *scroll_position += 1;
                            }
                        }
                        KeyCode::PageUp => {
                            *scroll_position = scroll_position.saturating_sub(10);
                        }
                        KeyCode::PageDown => {
                            let max_scroll = self.current_history.len().saturating_sub(1);
                            *scroll_position = (*scroll_position + 10).min(max_scroll);
                        }
                        _ => {}
                    },
                    AppState::BreakdownDashboard {
                        view_mode,
                        selected_panel,
                        panel_scrolls,
                    } => match key.code {
                        KeyCode::Esc => {
                            self.state = AppState::Dashboard {
                                view_mode: view_mode.clone(),
                            };
                        }
                        KeyCode::Char('q') => should_break = true,
                        KeyCode::Tab => {
                            *selected_panel = (*selected_panel + 1) % 5;
                        }
                        KeyCode::BackTab => {
                            *selected_panel = if *selected_panel == 0 { 4 } else { *selected_panel - 1 };
                        }
                        KeyCode::Up => {
                            if panel_scrolls[*selected_panel] > 0 {
                                panel_scrolls[*selected_panel] -= 1;
                            }
                        }
                        KeyCode::Down => {
                            panel_scrolls[*selected_panel] += 1;
                        }
                        _ => {}
                    },
                }

                if should_break {
                    break;
                }
            }
        }

        let _ = disable_raw_mode();
        let _ = execute!(
            terminal.backend_mut(),
            LeaveAlternateScreen,
            DisableMouseCapture
        );
        Ok(())
    }

    pub fn draw(&self, f: &mut Frame) {
        crate::ui::render::draw(self, f);
    }

    pub fn draw_dashboard(&self, f: &mut Frame, area: ratatui::layout::Rect, view_mode: &ViewMode) {
        crate::ui::render::draw_dashboard(self, f, area, view_mode);
    }

    pub fn draw_bar_chart(
        &self,
        f: &mut Frame,
        area: ratatui::layout::Rect,
        title: &str,
        bar_data: &[HierarchicalDisplayItem],
    ) {
        crate::ui::render::draw_bar_chart(self, f, area, title, bar_data);
    }

    pub fn draw_pie_chart(
        &self,
        f: &mut Frame,
        area: ratatui::layout::Rect,
        data: &[HierarchicalDisplayItem],
    ) {
        crate::ui::render::draw_pie_chart(self, f, area, data);
    }

    pub fn draw_timeline(&self, f: &mut Frame, area: ratatui::layout::Rect, view_mode: &ViewMode) {
        crate::ui::render::draw_timeline(self, f, area, view_mode);
    }

    pub fn draw_afk(&self, f: &mut Frame, area: ratatui::layout::Rect) {
        crate::ui::render::draw_afk(self, f, area);
    }

    pub fn draw_file_breakdown_section_with_style(
        &self,
        f: &mut Frame,
        area: ratatui::layout::Rect,
        scroll_position: usize,
        style: ratatui::style::Style,
    ) {
        crate::ui::render::draw_file_breakdown_section_with_style(self, f, area, scroll_position, style);
    }

    pub fn centered_rect(
        percent_x: u16,
        percent_y: u16,
        r: ratatui::layout::Rect,
    ) -> ratatui::layout::Rect {
        crate::ui::render::centered_rect(percent_x, percent_y, r)
    }

    fn start_app_selection(&mut self) {
        if !self.daily_usage.is_empty() {
            let initial_unique_id = self.daily_usage[0].unique_id.clone();
            self.state = AppState::SelectingApp {
                selected_index: 0,
                selected_unique_id: initial_unique_id,
            };
        }
    }

    fn start_rename_app(&mut self, unique_id: String) {
        let display_name = self
            .daily_usage
            .iter()
            .find(|item| item.unique_id == unique_id)
            .map(|item| item.display_name.clone())
            .unwrap_or_else(|| unique_id.clone());
        self.state = AppState::Input {
            prompt: format!("Rename '{}' to", display_name),
            buffer: String::new(),
            action: InputAction::RenameApp { old_name: unique_id },
        };
    }

    fn start_category_selection(&mut self) {
        if !self.daily_usage.is_empty() {
            let initial_unique_id = self.daily_usage[0].unique_id.clone();
            self.state = AppState::SelectingCategory {
                selected_index: 0,
                selected_unique_id: initial_unique_id,
                scroll_offset: 0,
            };
        }
    }

    fn start_category_menu(&mut self, unique_id: String) {
        self.state = AppState::CategoryMenu {
            unique_id,
            selected_index: 0,
            scroll_offset: 0,
        };
    }

    pub fn get_category_options(&self) -> Vec<String> {
        self.categories.clone()
    }

    pub async fn refresh_categories(&mut self) -> Result<()> {
        let mut categories = commands::get_category_options();
        if let Ok(custom_cats) = self.database.get_custom_categories().await {
            for cat in custom_cats {
                if !categories.contains(&cat) {
                    categories.insert(categories.len() - 1, cat);
                }
            }
        }
        self.categories = categories;
        Ok(())
    }

    async fn handle_category_selection(&mut self, app_name: String, category: String) -> Result<()> {
        if category == "➕ Create New Category" {
            self.state = AppState::Input {
                prompt: format!("Enter custom category for '{}' (e.g., 🎮 Gaming)", app_name),
                buffer: String::new(),
                action: InputAction::CreateCategory { app_name },
            };
        } else {
            let mut ctx = CommandContext {
                database: &self.database,
                current_session: &mut self.current_session,
                logs: &mut self.logs,
            };
            let result = commands::execute_update_category(&mut ctx, &app_name, &category).await?;
            if result.should_refresh {
                self.refresh_all_data().await?;
            }
            self.state = AppState::Dashboard {
                view_mode: self.current_view_mode.clone(),
            };
        }
        Ok(())
    }

    pub fn is_afk(&self, _threshold_secs: i64) -> bool {
        self.latest_session
            .as_ref()
            .and_then(|s| s.is_afk)
            .unwrap_or(false)
    }

    pub fn clean_app_name(app_name: &str) -> String {
        app_name
            .strip_prefix("gnome-")
            .unwrap_or(app_name)
            .to_string()
    }

    pub fn categorize_app(app: &str) -> (String, Color) {
        let cat = crate::daemon::service::Daemon::categorize_app(app);
        Self::category_from_string(cat)
    }

    pub fn category_from_string(category: &str) -> (String, Color) {
        match category {
            "💻 Development" => ("💻 Development".to_string(), Color::Yellow),
            "🌐 Browsing" => ("🌐 Browsing".to_string(), Color::Blue),
            "💬 Communication" => ("💬 Communication".to_string(), Color::Green),
            "🎵 Media" => ("🎵 Media".to_string(), Color::Magenta),
            "📁 Files" => ("📁 Files".to_string(), Color::Cyan),
            "📧 Email" => ("📧 Email".to_string(), Color::LightYellow),
            "📄 Office" => ("📄 Office".to_string(), Color::LightBlue),
            "📦 Other" => ("📦 Other".to_string(), Color::White),
            other => (other.to_string(), Color::LightMagenta),
        }
    }

    pub fn get_app_category(&self, app: &str) -> (String, Color) {
        for session in &self.current_history {
            if session.app_name == app
                && let Some(stored_category) = &session.category
            {
                return Self::category_from_string(stored_category);
            }
        }
        Self::categorize_app(app)
    }

    pub fn export_history_csv(&self) {
        let path = "/tmp/hustle-tracker-export.csv";
        let mut out = String::from("app_name,window_name,start_time,duration,category\n");
        for s in &self.current_history {
            out.push_str(&format!(
                "{},{},{},{},{}\n",
                s.app_name.replace(',', " "),
                s.window_name.clone().unwrap_or_default().replace(',', " "),
                s.start_time,
                s.duration,
                s.category.clone().unwrap_or_default()
            ));
        }
        let _ = std::fs::write(path, out);
        log::info!("Exported history to {}", path);
    }

    async fn refresh_all_data(&mut self) -> Result<()> {
        self.daemon_pid = lock::read_running_pid(&self.lock_path);
        self.latest_session = self.database.get_latest_session().await.unwrap_or(None);
        if let Some(ref s) = self.latest_session {
            self.current_app = s.app_name.clone();
        }

        self.usage = self.database.get_app_usage().await?;
        self.current_history = match &self.current_view_mode {
            ViewMode::Daily => self.database.get_daily_sessions().await.unwrap_or_default(),
            ViewMode::Weekly => self.database.get_weekly_sessions().await.unwrap_or_default(),
            ViewMode::Monthly => self.database.get_monthly_sessions().await.unwrap_or_default(),
        };
        if let Some(q) = &self.search_filter {
            let q = q.to_lowercase();
            self.current_history.retain(|s| {
                s.app_name.to_lowercase().contains(&q)
                    || s.window_name
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&q)
            });
        }

        self.daily_usage = crate::ui::hierarchical::create_hierarchical_usage(&self.current_history);
        self.weekly_usage = self.daily_usage.clone();
        self.monthly_usage = self.daily_usage.clone();

        self.flat_daily_usage = self.database.get_daily_usage().await?;
        self.history = self.database.get_recent_sessions(30).await?;
        self.goal_minutes = self.database.get_daily_goal_minutes().await.unwrap_or(120);
        self.today_minutes = self.database.get_today_total_minutes().await.unwrap_or(0);

        let totals = self
            .database
            .get_daily_totals_last_n(30)
            .await
            .unwrap_or_default();
        let map: std::collections::HashMap<chrono::NaiveDate, i64> = totals.into_iter().collect();
        let mut streak = 0i64;
        let mut day = Local::now().date_naive();
        while map.get(&day).copied().unwrap_or(0) >= self.goal_minutes && streak < 30 {
            streak += 1;
            day -= chrono::Duration::days(1);
        }
        self.streak_days = streak;
        Ok(())
    }

    fn load_breakdown_data_from_history(&mut self) {
        self.browser_breakdown =
            crate::ui::hierarchical::create_browser_breakdown(&self.current_history);
        self.project_breakdown =
            crate::ui::hierarchical::create_project_breakdown(&self.current_history);
        self.file_breakdown = crate::ui::hierarchical::create_file_breakdown(&self.current_history);
        self.terminal_breakdown =
            crate::ui::hierarchical::create_terminal_breakdown(&self.current_history);

        let mut category_map: BTreeMap<String, i64> = BTreeMap::new();
        for session in &self.current_history {
            if session.is_afk.unwrap_or(false) {
                continue;
            }
            if let Some(category) = &session.category {
                *category_map.entry(category.clone()).or_insert(0) += session.duration;
            }
        }
        self.category_breakdown = category_map.into_iter().collect();
        self.category_breakdown.sort_by(|a, b| b.1.cmp(&a.1));
    }

    async fn handle_input(&mut self) -> Result<()> {
        let (buffer, action) = if let AppState::Input { buffer, action, .. } = &self.state {
            (buffer.clone(), action.clone())
        } else {
            return Ok(());
        };

        match action {
            InputAction::RenameApp { old_name } => {
                let mut ctx = CommandContext {
                    database: &self.database,
                    current_session: &mut self.current_session,
                    logs: &mut self.logs,
                };
                let result = commands::execute_rename_app(&mut ctx, &old_name, &buffer).await?;
                if result.should_refresh {
                    self.refresh_all_data().await?;
                }
                self.state = AppState::Dashboard {
                    view_mode: self.current_view_mode.clone(),
                };
            }
            InputAction::CreateCategory { app_name } => {
                let mut ctx = CommandContext {
                    database: &self.database,
                    current_session: &mut self.current_session,
                    logs: &mut self.logs,
                };
                let result = commands::execute_create_category(&mut ctx, &app_name, &buffer).await?;
                if result.should_refresh {
                    self.refresh_all_data().await?;
                    self.refresh_categories().await?;
                }
                self.state = AppState::Dashboard {
                    view_mode: self.current_view_mode.clone(),
                };
            }
            InputAction::Search => {
                if buffer.trim().is_empty() {
                    self.search_filter = None;
                } else {
                    self.search_filter = Some(buffer);
                }
                self.refresh_all_data().await?;
                self.state = AppState::Dashboard {
                    view_mode: self.current_view_mode.clone(),
                };
            }
        }
        Ok(())
    }
}
