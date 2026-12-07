use chrono::Local;
use hustle_tracker::daemon::lock::{self, DaemonLock};
use hustle_tracker::database::connection::Database;
use hustle_tracker::models::session::Session;
use hustle_tracker::rules::Rule;
use hustle_tracker::tracker::input::InputMetrics;
use hustle_tracker::web::analytics;

fn make_session(app: &str, duration: i64) -> Session {
    Session {
        id: None,
        event_id: None,
        device_id: Some("test-device-1".to_string()),
        app_name: app.to_string(),
        window_name: Some(format!("{} - main.rs", app)),
        start_time: Local::now(),
        duration,
        category: Some("💻 Development".to_string()),
        browser_url: None,
        browser_page_title: None,
        browser_notification_count: None,
        browser_page_title_renamed: None,
        browser_page_title_category: None,
        terminal_username: None,
        terminal_hostname: None,
        terminal_directory: None,
        terminal_project_name: Some("hustle-tracker".to_string()),
        terminal_directory_renamed: None,
        terminal_directory_category: None,
        editor_filename: None,
        editor_filepath: None,
        editor_project_path: None,
        editor_language: None,
        editor_filename_renamed: None,
        editor_filename_category: None,
        tmux_window_name: None,
        tmux_pane_count: None,
        terminal_multiplexer: None,
        tmux_window_name_renamed: None,
        tmux_window_name_category: None,
        ide_project_name: None,
        ide_file_open: None,
        ide_workspace: None,
        parsed_data: None,
        parsing_success: Some(true),
        is_afk: Some(false),
        is_idle: Some(false),
        idle_accumulation_secs: Some(0),
        keystroke_count: Some(120),
        backspace_count: Some(10),
        mouse_click_count: Some(15),
        scroll_ticks: Some(40),
        synced_at: None,
        workspace: Some("1".to_string()),
        monitor: Some("monitor-0".to_string()),
        git_repo: Some("hustle-tracker".to_string()),
        git_branch: Some("main".to_string()),
        browser_domain: None,
        productivity_score: Some(2),
    }
}

#[tokio::test]
async fn sqlite_crud_and_aggregations() {
    let db = Database::new("sqlite::memory:").await.unwrap();
    db.register_device("test-device-1", "test-host", "linux")
        .await
        .unwrap();

    let mut s1 = make_session("ghostty", 300);
    let id1 = db.insert_session(&s1).await.unwrap();
    assert!(id1 > 0);
    s1.id = Some(id1);
    s1.duration = 420;
    db.update_session(&s1).await.unwrap();

    let latest = db.get_latest_session().await.unwrap().unwrap();
    assert_eq!(latest.id, Some(id1));
    assert_eq!(latest.duration, 420);
    assert_eq!(latest.keystroke_count, Some(120));

    let daily = db.get_daily_sessions().await.unwrap();
    assert_eq!(daily.len(), 1);

    let usage = db.get_daily_usage().await.unwrap();
    assert_eq!(usage, vec![("ghostty".to_string(), 420)]);

    let today_mins = db.get_today_total_minutes().await.unwrap();
    assert_eq!(today_mins, 7);

    // Rename persistence
    db.set_app_rename("ghostty", "Terminal").await.unwrap();
    let mut s2 = make_session("ghostty", 60);
    db.apply_renames_and_categories(&mut s2).await.unwrap();
    assert_eq!(s2.app_name, "Terminal");

    // Goals
    assert_eq!(db.get_daily_goal_minutes().await.unwrap(), 120);
    db.set_daily_goal_minutes(180).await.unwrap();
    assert_eq!(db.get_daily_goal_minutes().await.unwrap(), 180);

    // Rules + retroactive re-apply
    let rule_id = db
        .create_rule(&Rule {
            id: None,
            name: "Override Terminal Project".to_string(),
            priority: 100,
            match_field: "app_name".to_string(),
            match_pattern: "ghostty".to_string(),
            is_regex: false,
            category: Some("💻 Development".to_string()),
            project_override: Some("core-rewrite".to_string()),
            productivity_score: Some(2),
            is_excluded: false,
        })
        .await
        .unwrap();
    assert!(rule_id > 0);
    let updated = db.apply_rules_to_all_sessions().await.unwrap();
    assert_eq!(updated, 1);

    // Analytics overview
    let sessions = db.get_daily_sessions().await.unwrap();
    let devices = db.list_devices().await.unwrap();
    let overview = analytics::build_overview(1, &sessions, sessions.first(), devices, 180, 7, 0);
    assert_eq!(overview.summary.total_active_secs, 420);
    assert_eq!(overview.summary.focus_score, 100);
    assert_eq!(overview.projects.len(), 1);
    assert_eq!(overview.projects[0].name, "hustle-tracker");
}

#[test]
fn input_metrics_lock_free_counters() {
    let metrics = InputMetrics::new();
    metrics.inc_keystroke(false);
    metrics.inc_keystroke(true);
    metrics.inc_mouse_click();
    metrics.add_scroll(5);

    let snap = metrics.take_snapshot();
    assert_eq!(snap.keystrokes, 2);
    assert_eq!(snap.backspaces, 1);
    assert_eq!(snap.mouse_clicks, 1);
    assert_eq!(snap.scroll_ticks, 5);

    // Drained after snapshot
    let snap2 = metrics.take_snapshot();
    assert_eq!(snap2.keystrokes, 0);
    assert!(metrics.idle_secs() <= 1);
}

#[test]
fn daemon_lock_enforces_single_instance() {
    let tmp = std::env::temp_dir().join(format!("hustle_test_{}.lock", std::process::id()));
    let _ = std::fs::remove_file(&tmp);

    let guard = DaemonLock::acquire(&tmp).unwrap();
    assert_eq!(lock::read_running_pid(&tmp), Some(std::process::id()));

    // Second acquire must fail while first guard is held
    assert!(DaemonLock::acquire(&tmp).is_err());

    drop(guard);
    assert_eq!(lock::read_running_pid(&tmp), None);
}

#[tokio::test]
async fn multi_device_sync_upsert_is_idempotent() {
    let win_db = Database::new("sqlite::memory:").await.unwrap();
    let hub_db = Database::new("sqlite::memory:").await.unwrap();

    let mut s = make_session("Code.exe", 180);
    s.device_id = Some("win-device-1".to_string());
    win_db.insert_session(&s).await.unwrap();

    let unsynced = win_db.get_unsynced_sessions(100).await.unwrap();
    assert_eq!(unsynced.len(), 1);
    let eid = unsynced[0].event_id.clone().unwrap();

    // Hub receives push twice (second time with longer duration)
    hub_db
        .register_device("win-device-1", "Gaming-PC", "windows")
        .await
        .unwrap();
    hub_db.upsert_synced_session(&unsynced[0]).await.unwrap();

    let mut updated = unsynced[0].clone();
    updated.duration = 360;
    hub_db.upsert_synced_session(&updated).await.unwrap();

    // Must be 1 deduplicated row with updated duration 360
    let hub_sessions = hub_db.get_daily_sessions().await.unwrap();
    assert_eq!(hub_sessions.len(), 1);
    assert_eq!(hub_sessions[0].duration, 360);
    assert_eq!(hub_sessions[0].device_id.as_deref(), Some("win-device-1"));

    // Mark synced on Windows side
    win_db.mark_sessions_synced(&[eid], 1_700_000_000).await.unwrap();
    assert!(win_db.get_unsynced_sessions(100).await.unwrap().is_empty());
}
