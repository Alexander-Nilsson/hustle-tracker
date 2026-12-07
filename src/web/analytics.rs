//! Rich analytics aggregation for the Web Dashboard API.
//!
//! Computes focus score, deep work blocks (>=25m), context switches, input
//! cadence, unified projects (git + terminal + IDE), browser domains,
//! workspaces, 24h hourly breakdown, and 7x24 heatmap from session slices.

use chrono::{Datelike, Local, Timelike};
use serde::Serialize;
use std::collections::HashMap;

use crate::database::connection::DeviceInfo;
use crate::models::session::Session;

#[derive(Debug, Serialize)]
pub struct OverviewResponse {
    pub days: i64,
    pub summary: SummaryStats,
    pub live_session: Option<SessionSummary>,
    pub devices: Vec<DeviceInfo>,
    pub apps: Vec<AppStat>,
    pub categories: Vec<NamedDuration>,
    pub projects: Vec<ProjectStat>,
    pub domains: Vec<NamedDuration>,
    pub workspaces: Vec<NamedDuration>,
    pub hourly: Vec<HourlyBucket>,
    pub heatmap: [[i64; 24]; 7],
    pub timeline: Vec<TimelineSlice>,
}

#[derive(Debug, Serialize)]
pub struct SummaryStats {
    pub total_active_secs: i64,
    pub total_afk_secs: i64,
    pub deep_work_secs: i64,
    pub focus_score: i32,
    pub context_switches: i64,
    pub avg_session_secs: i64,
    pub keystrokes: i64,
    pub backspaces: i64,
    pub mouse_clicks: i64,
    pub scroll_ticks: i64,
    pub wpm: f64,
    pub backspace_ratio: f64,
    pub goal_minutes: i64,
    pub today_minutes: i64,
    pub streak_days: i64,
}

#[derive(Debug, Serialize)]
pub struct SessionSummary {
    pub app_name: String,
    pub window_name: Option<String>,
    pub category: Option<String>,
    pub project: Option<String>,
    pub git_branch: Option<String>,
    pub browser_domain: Option<String>,
    pub workspace: Option<String>,
    pub duration: i64,
    pub is_afk: bool,
}

#[derive(Debug, Serialize)]
pub struct AppStat {
    pub name: String,
    pub duration: i64,
    pub category: String,
    pub keystrokes: i64,
    pub sessions: i64,
    pub productivity_score: i32,
}

#[derive(Debug, Serialize)]
pub struct NamedDuration {
    pub name: String,
    pub duration: i64,
}

#[derive(Debug, Serialize)]
pub struct ProjectStat {
    pub name: String,
    pub duration: i64,
    pub git_branch: Option<String>,
    pub apps: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct HourlyBucket {
    pub hour: u32,
    pub total_secs: i64,
    pub by_category: HashMap<String, i64>,
}

#[derive(Debug, Serialize)]
pub struct TimelineSlice {
    pub id: Option<i64>,
    pub start_ts: i64,
    pub start_iso: String,
    pub duration: i64,
    pub app_name: String,
    pub window_name: Option<String>,
    pub category: String,
    pub project: Option<String>,
    pub browser_domain: Option<String>,
    pub is_afk: bool,
    pub productivity_score: i32,
}

pub fn build_overview(
    days: i64,
    sessions: &[Session],
    live_session: Option<&Session>,
    devices: Vec<DeviceInfo>,
    goal_minutes: i64,
    today_minutes: i64,
    streak_days: i64,
) -> OverviewResponse {
    let mut total_active_secs = 0i64;
    let mut total_afk_secs = 0i64;
    let mut keystrokes = 0i64;
    let mut backspaces = 0i64;
    let mut mouse_clicks = 0i64;
    let mut scroll_ticks = 0i64;
    let mut weighted_score_sum = 0i64;
    let mut active_session_count = 0i64;

    let mut app_map: HashMap<String, (i64, String, i64, i64, i32)> = HashMap::new();
    let mut cat_map: HashMap<String, i64> = HashMap::new();
    let mut proj_map: HashMap<String, (i64, Option<String>, Vec<String>)> = HashMap::new();
    let mut domain_map: HashMap<String, i64> = HashMap::new();
    let mut ws_map: HashMap<String, i64> = HashMap::new();

    let mut hourly: Vec<HourlyBucket> = (0..24)
        .map(|h| HourlyBucket {
            hour: h,
            total_secs: 0,
            by_category: HashMap::new(),
        })
        .collect();
    let mut heatmap = [[0i64; 24]; 7];

    // Sort chronologically for deep-work block calculation & timeline
    let mut chrono_sessions: Vec<&Session> = sessions.iter().collect();
    chrono_sessions.sort_by_key(|s| s.start_time.timestamp());

    let mut deep_work_secs = 0i64;
    let mut current_focus_block = 0i64;
    let mut last_focus_end_ts: Option<i64> = None;

    let mut timeline = Vec::with_capacity(chrono_sessions.len());

    for s in &chrono_sessions {
        let dur = s.duration.max(0);
        let is_afk = s.is_afk.unwrap_or(false) || s.is_idle.unwrap_or(false);
        let cat = s
            .category
            .clone()
            .unwrap_or_else(|| "📦 Other".to_string());
        let score = s.productivity_score.unwrap_or(0);
        let project = extract_project(s);

        timeline.push(TimelineSlice {
            id: s.id,
            start_ts: s.start_time.timestamp(),
            start_iso: s.start_time.to_rfc3339(),
            duration: dur,
            app_name: s.app_name.clone(),
            window_name: s.window_name.clone(),
            category: cat.clone(),
            project: project.clone(),
            browser_domain: s.browser_domain.clone(),
            is_afk,
            productivity_score: score,
        });

        if is_afk {
            total_afk_secs += dur;
            if current_focus_block >= 1500 {
                deep_work_secs += current_focus_block;
            }
            current_focus_block = 0;
            last_focus_end_ts = None;
            continue;
        }

        total_active_secs += dur;
        active_session_count += 1;
        keystrokes += s.keystroke_count.unwrap_or(0);
        backspaces += s.backspace_count.unwrap_or(0);
        mouse_clicks += s.mouse_click_count.unwrap_or(0);
        scroll_ticks += s.scroll_ticks.unwrap_or(0);
        // Map score -2..+2 to 0..100 -> (score + 2) * 25
        weighted_score_sum += dur * ((score.clamp(-2, 2) + 2) as i64 * 25);

        // Deep work block: contiguous productive sessions (score >= 1) with gaps <= 2m
        if score >= 1 {
            let start_ts = s.start_time.timestamp();
            let gap = last_focus_end_ts.map(|e| start_ts - e).unwrap_or(0);
            if gap <= 120 {
                current_focus_block += dur;
            } else {
                if current_focus_block >= 1500 {
                    deep_work_secs += current_focus_block;
                }
                current_focus_block = dur;
            }
            last_focus_end_ts = Some(start_ts + dur);
        } else {
            if current_focus_block >= 1500 {
                deep_work_secs += current_focus_block;
            }
            current_focus_block = 0;
            last_focus_end_ts = None;
        }

        // Apps
        let entry = app_map
            .entry(s.app_name.clone())
            .or_insert_with(|| (0, cat.clone(), 0, 0, score));
        entry.0 += dur;
        entry.2 += s.keystroke_count.unwrap_or(0);
        entry.3 += 1;

        // Categories
        *cat_map.entry(cat.clone()).or_insert(0) += dur;

        // Projects
        if let Some(proj) = project {
            let pe = proj_map
                .entry(proj)
                .or_insert_with(|| (0, s.git_branch.clone(), Vec::new()));
            pe.0 += dur;
            if pe.1.is_none() && s.git_branch.is_some() {
                pe.1 = s.git_branch.clone();
            }
            if !pe.2.contains(&s.app_name) {
                pe.2.push(s.app_name.clone());
            }
        }

        // Browser domains
        if let Some(ref dom) = s.browser_domain {
            *domain_map.entry(dom.clone()).or_insert(0) += dur;
        }

        // Workspaces
        if let Some(ref ws) = s.workspace {
            *ws_map.entry(ws.clone()).or_insert(0) += dur;
        }

        // Hourly & 7x24 Heatmap
        let local_dt = s.start_time.with_timezone(&Local);
        let h = local_dt.hour() as usize;
        let dow = local_dt.weekday().num_days_from_monday() as usize;
        if h < 24 {
            hourly[h].total_secs += dur;
            *hourly[h].by_category.entry(cat).or_insert(0) += dur;
            if dow < 7 {
                heatmap[dow][h] += dur;
            }
        }
    }

    if current_focus_block >= 1500 {
        deep_work_secs += current_focus_block;
    }

    let focus_score = if total_active_secs > 0 {
        (weighted_score_sum / total_active_secs).clamp(0, 100) as i32
    } else {
        0
    };

    let avg_session_secs = if active_session_count > 0 {
        total_active_secs / active_session_count
    } else {
        0
    };

    let active_mins = (total_active_secs as f64 / 60.0).max(1.0);
    let wpm = (keystrokes as f64 / 5.0) / active_mins;
    let backspace_ratio = if keystrokes > 0 {
        (backspaces as f64 / keystrokes as f64) * 100.0
    } else {
        0.0
    };

    let mut apps: Vec<AppStat> = app_map
        .into_iter()
        .map(|(name, (duration, category, ks, count, score))| AppStat {
            name,
            duration,
            category,
            keystrokes: ks,
            sessions: count,
            productivity_score: score,
        })
        .collect();
    apps.sort_by(|a, b| b.duration.cmp(&a.duration));

    let categories = sort_named(cat_map);
    let domains = sort_named(domain_map);
    let workspaces = sort_named(ws_map);

    let mut projects: Vec<ProjectStat> = proj_map
        .into_iter()
        .map(|(name, (duration, git_branch, apps))| ProjectStat {
            name,
            duration,
            git_branch,
            apps,
        })
        .collect();
    projects.sort_by(|a, b| b.duration.cmp(&a.duration));

    let live = live_session.map(|s| SessionSummary {
        app_name: s.app_name.clone(),
        window_name: s.window_name.clone(),
        category: s.category.clone(),
        project: extract_project(s),
        git_branch: s.git_branch.clone(),
        browser_domain: s.browser_domain.clone(),
        workspace: s.workspace.clone(),
        duration: Local::now()
            .signed_duration_since(s.start_time)
            .num_seconds()
            .max(s.duration),
        is_afk: s.is_afk.unwrap_or(false),
    });

    OverviewResponse {
        days,
        summary: SummaryStats {
            total_active_secs,
            total_afk_secs,
            deep_work_secs,
            focus_score,
            context_switches: active_session_count,
            avg_session_secs,
            keystrokes,
            backspaces,
            mouse_clicks,
            scroll_ticks,
            wpm,
            backspace_ratio,
            goal_minutes,
            today_minutes,
            streak_days,
        },
        live_session: live,
        devices,
        apps,
        categories,
        projects,
        domains,
        workspaces,
        hourly,
        heatmap,
        timeline,
    }
}

fn extract_project(s: &Session) -> Option<String> {
    s.git_repo
        .clone()
        .or_else(|| s.terminal_project_name.clone())
        .or_else(|| s.ide_project_name.clone())
        .or_else(|| s.editor_project_path.clone())
}

fn sort_named(map: HashMap<String, i64>) -> Vec<NamedDuration> {
    let mut vec: Vec<NamedDuration> = map
        .into_iter()
        .map(|(name, duration)| NamedDuration { name, duration })
        .collect();
    vec.sort_by(|a, b| b.duration.cmp(&a.duration));
    vec
}
