//! User-editable rule engine for categorizing, assigning projects, scoring
//! productivity (-2..+2), and redacting/excluding sensitive windows.

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::models::session::Session;

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct Rule {
    pub id: Option<i64>,
    pub name: String,
    pub priority: i64,
    /// One of: "app_name", "window_name", "browser_domain", "git_repo", "terminal_directory"
    pub match_field: String,
    pub match_pattern: String,
    pub is_regex: bool,
    pub category: Option<String>,
    pub project_override: Option<String>,
    pub productivity_score: Option<i32>,
    pub is_excluded: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RuleEvaluation {
    pub matched_rule: Option<String>,
    pub category: Option<String>,
    pub project_override: Option<String>,
    pub productivity_score: Option<i32>,
    pub is_excluded: bool,
}

impl Rule {
    pub fn matches(&self, session: &Session) -> bool {
        let target = match self.match_field.as_str() {
            "app_name" => Some(session.app_name.as_str()),
            "window_name" => session.window_name.as_deref(),
            "browser_domain" => session.browser_domain.as_deref(),
            "git_repo" => session.git_repo.as_deref(),
            "terminal_directory" => session.terminal_directory.as_deref(),
            _ => None,
        };

        let Some(value) = target else {
            return false;
        };

        if self.is_regex {
            Regex::new(&self.match_pattern)
                .map(|re| re.is_match(value))
                .unwrap_or(false)
        } else {
            value
                .to_lowercase()
                .contains(&self.match_pattern.to_lowercase())
        }
    }
}

/// Evaluate user rules (in priority order) against a session.
/// Returns the first matching rule's overrides, or default productivity score if none match.
pub fn evaluate_rules(rules: &[Rule], session: &Session) -> RuleEvaluation {
    for rule in rules {
        if rule.matches(session) {
            return RuleEvaluation {
                matched_rule: Some(rule.name.clone()),
                category: rule.category.clone(),
                project_override: rule.project_override.clone(),
                productivity_score: rule.productivity_score,
                is_excluded: rule.is_excluded,
            };
        }
    }

    // Sensible default productivity score (-2 distracting .. +2 deep focus)
    let default_score = default_productivity_score(
        session.category.as_deref(),
        session.browser_domain.as_deref(),
    );

    RuleEvaluation {
        matched_rule: None,
        category: None,
        project_override: None,
        productivity_score: Some(default_score),
        is_excluded: false,
    }
}

/// Apply rule evaluation in-place onto a `Session`. Returns `true` if the session
/// is marked excluded by a privacy rule.
pub fn apply_rules_to_session(rules: &[Rule], session: &mut Session) -> bool {
    let eval = evaluate_rules(rules, session);
    if let Some(cat) = eval.category {
        session.category = Some(cat);
    }
    if let Some(proj) = eval.project_override {
        session.terminal_project_name = Some(proj);
    }
    if let Some(score) = eval.productivity_score {
        session.productivity_score = Some(score);
    }
    eval.is_excluded
}

pub fn default_productivity_score(category: Option<&str>, domain: Option<&str>) -> i32 {
    if let Some(d) = domain {
        match d {
            "github.com" | "gitlab.com" | "docs.rs" | "crates.io" | "stackoverflow.com"
            | "localhost" | "linear.app" | "figma.com" | "notion.so" => return 2,
            "youtube.com" | "reddit.com" | "x.com" | "twitch.tv" => return -2,
            _ => {}
        }
    }

    match category.unwrap_or("") {
        "💻 Development" => 2,
        "📄 Office" | "📁 Files" => 1,
        "💬 Communication" | "📧 Email" | "🌐 Browsing" => 0,
        "🎵 Media" => -1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Local;

    fn sample_session() -> Session {
        Session {
            id: None,
            event_id: None,
            device_id: None,
            app_name: "zen".to_string(),
            window_name: Some("rust-lang/rust - GitHub".to_string()),
            start_time: Local::now(),
            duration: 120,
            category: Some("🌐 Browsing".to_string()),
            browser_url: None,
            browser_page_title: None,
            browser_notification_count: None,
            browser_page_title_renamed: None,
            browser_page_title_category: None,
            terminal_username: None,
            terminal_hostname: None,
            terminal_directory: None,
            terminal_project_name: None,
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
            parsing_success: None,
            is_afk: Some(false),
            is_idle: Some(false),
            idle_accumulation_secs: Some(0),
            keystroke_count: Some(0),
            backspace_count: Some(0),
            mouse_click_count: Some(0),
            scroll_ticks: Some(0),
            synced_at: None,
            workspace: None,
            monitor: None,
            git_repo: None,
            git_branch: None,
            browser_domain: Some("github.com".to_string()),
            productivity_score: None,
        }
    }

    #[test]
    fn rule_matches_domain_and_overrides_category() {
        let mut s = sample_session();
        let rules = vec![Rule {
            id: Some(1),
            name: "GitHub is Dev".to_string(),
            priority: 100,
            match_field: "browser_domain".to_string(),
            match_pattern: "github.com".to_string(),
            is_regex: false,
            category: Some("💻 Development".to_string()),
            project_override: Some("open-source".to_string()),
            productivity_score: Some(2),
            is_excluded: false,
        }];

        let excluded = apply_rules_to_session(&rules, &mut s);
        assert!(!excluded);
        assert_eq!(s.category.as_deref(), Some("💻 Development"));
        assert_eq!(s.terminal_project_name.as_deref(), Some("open-source"));
        assert_eq!(s.productivity_score, Some(2));
    }
}
