//! The screens the picture run knows about.
//!
//! Each screen issue adds one `ScreenShot` here. `build` creates the screen from the recorded
//! data in its own folder (never real accounts, names, secrets or paths). It is called once per
//! theme and width, and must not start network calls.

use gpui_kit::{AnyView, App, Window};
use ortres_app::theme::Theme;

/// A screen the picture run draws. `Copy` so the runner can pass it to a window closure.
#[derive(Clone, Copy)]
pub struct ScreenShot {
    /// The name in `<screen-id>-<theme>-<size>.png`, e.g. `settings.general`.
    pub id: &'static str,
    pub build: fn(&Theme, &mut Window, &mut App) -> AnyView,
}

/// Every screen to picture, in manifest order.
pub static SCREENSHOTS: &[ScreenShot] = &[
    ScreenShot {
        id: "shell",
        build: crate::foundation::shell,
    },
    ScreenShot {
        id: "sidebar",
        build: crate::screens::sidebar,
    },
    ScreenShot {
        id: "thread-git",
        build: crate::screens::thread_git,
    },
    ScreenShot {
        id: "thread-details",
        build: crate::screens::thread_details,
    },
    ScreenShot {
        id: "thread-related",
        build: crate::screens::thread_related,
    },
    ScreenShot {
        id: "worktrees",
        build: crate::screens::worktrees,
    },
    ScreenShot {
        id: "script-editor",
        build: crate::screens::script_editor,
    },
    ScreenShot {
        id: "command-palette",
        build: crate::screens::command_palette,
    },
    ScreenShot {
        id: "command-palette-search",
        build: crate::screens::command_palette_search,
    },
    ScreenShot {
        id: "notifications",
        build: crate::screens::notifications,
    },
    ScreenShot {
        id: "updates",
        build: crate::screens::updates,
    },
    ScreenShot {
        id: "snooze-date",
        build: crate::screens::snooze_date,
    },
    ScreenShot {
        id: "snooze-duration",
        build: crate::screens::snooze_duration,
    },
    ScreenShot {
        id: "controls",
        build: crate::foundation::controls,
    },
    ScreenShot {
        id: "markdown",
        build: crate::foundation::markdown,
    },
    ScreenShot {
        id: "marketplace",
        build: crate::screens::marketplace,
    },
    ScreenShot {
        id: "marketplace.detail",
        build: crate::screens::marketplace_detail,
    },
    ScreenShot {
        id: "marketplace.install",
        build: crate::screens::marketplace_install,
    },
    ScreenShot {
        id: "add-project",
        build: crate::screens::add_project,
    },
    ScreenShot {
        id: "pair",
        build: crate::screens::pair,
    },
    ScreenShot {
        id: "add-project.machine",
        build: crate::screens::add_project_machine,
    },
    ScreenShot {
        id: "add-project.browse",
        build: crate::screens::add_project_browse,
    },
    ScreenShot {
        id: "add-project.repository",
        build: crate::screens::add_project_repository,
    },
    ScreenShot {
        id: "add-project.sources",
        build: crate::screens::add_project_sources,
    },
    ScreenShot {
        id: "add-project.clone",
        build: crate::screens::add_project_clone,
    },
    ScreenShot {
        id: "add-project.new",
        build: crate::screens::add_project_new,
    },
    ScreenShot {
        id: "search",
        build: crate::screens::search,
    },
    ScreenShot {
        id: "settings-about",
        build: crate::screens::settings_about,
    },
    ScreenShot {
        id: "settings-access",
        build: crate::screens::settings_access,
    },
    ScreenShot {
        id: "settings-agent-profiles",
        build: crate::screens::settings_agent_profiles,
    },
    ScreenShot {
        id: "settings-appearance",
        build: crate::screens::settings_appearance,
    },
    ScreenShot {
        id: "settings-archived",
        build: crate::screens::settings_archived,
    },
    ScreenShot {
        id: "settings-chat",
        build: crate::screens::settings_chat,
    },
    ScreenShot {
        id: "settings-skills",
        build: crate::screens::settings_skills,
    },
    ScreenShot {
        id: "settings-threads",
        build: crate::screens::settings_threads,
    },
    ScreenShot {
        id: "settings-browser",
        build: crate::screens::settings_browser,
    },
    ScreenShot {
        id: "settings-connections",
        build: crate::screens::settings_connections,
    },
    ScreenShot {
        id: "settings-connections-list",
        build: crate::screens::settings_connections_list,
    },
    ScreenShot {
        id: "settings-connections-several",
        build: crate::screens::settings_connections_several,
    },
    ScreenShot {
        id: "settings-connections-add",
        build: crate::screens::settings_connections_add,
    },
    ScreenShot {
        id: "settings-connections-link",
        build: crate::screens::settings_connections_link,
    },
    ScreenShot {
        id: "settings-devices",
        build: crate::screens::settings_devices,
    },
    ScreenShot {
        id: "settings-diagnostics",
        build: crate::screens::settings_diagnostics,
    },
    ScreenShot {
        id: "settings-diffs",
        build: crate::screens::settings_diffs,
    },
    ScreenShot {
        id: "settings-worktrees",
        build: crate::screens::settings_worktrees,
    },
    ScreenShot {
        id: "settings-general",
        build: crate::screens::settings_general,
    },
    ScreenShot {
        id: "settings-inference",
        build: crate::screens::settings_inference,
    },
    ScreenShot {
        id: "settings-keybindings",
        build: crate::screens::settings_keybindings,
    },
    ScreenShot {
        id: "settings-labs",
        build: crate::screens::settings_labs,
    },
    ScreenShot {
        id: "settings-projects",
        build: crate::screens::settings_projects,
    },
    ScreenShot {
        id: "settings-providers",
        build: crate::screens::settings_providers,
    },
    ScreenShot {
        id: "settings-scheduled-tasks",
        build: crate::screens::settings_scheduled_tasks,
    },
    ScreenShot {
        id: "settings-secrets",
        build: crate::screens::settings_secrets,
    },
    ScreenShot {
        id: "settings-snap-shot",
        build: crate::screens::settings_snap_shot,
    },
    ScreenShot {
        id: "settings-source-control",
        build: crate::screens::settings_source_control,
    },
    ScreenShot {
        id: "settings-source-control-hosts",
        build: crate::screens::settings_source_control_hosts,
    },
    ScreenShot {
        id: "settings-source-control-trackers",
        build: crate::screens::settings_source_control_trackers,
    },
    ScreenShot {
        id: "settings-source-control-writing",
        build: crate::screens::settings_source_control_writing,
    },
    ScreenShot {
        id: "settings-storage",
        build: crate::screens::settings_storage,
    },
    ScreenShot {
        id: "settings-themes",
        build: crate::screens::settings_themes,
    },
    ScreenShot {
        id: "settings-themes-editor",
        build: crate::screens::settings_themes_editor,
    },
    ScreenShot {
        id: "settings-themes-import",
        build: crate::screens::settings_themes_import,
    },
    ScreenShot {
        id: "settings-voice",
        build: crate::screens::settings_voice,
    },
    ScreenShot {
        id: "thread-new",
        build: crate::screens::thread_new,
    },
    ScreenShot {
        id: "thread-message",
        build: crate::screens::thread_message,
    },
    ScreenShot {
        id: "thread-models",
        build: crate::screens::thread_models,
    },
    ScreenShot {
        id: "thread-working",
        build: crate::screens::thread_working,
    },
    ScreenShot {
        id: "thread-approval",
        build: crate::screens::thread_approval,
    },
    ScreenShot {
        id: "thread-question",
        build: crate::screens::thread_question,
    },
    ScreenShot {
        id: "thread-menu",
        build: crate::screens::thread_menu,
    },
    ScreenShot {
        id: "thread-stash",
        build: crate::screens::thread_stash,
    },
    ScreenShot {
        id: "thread-page",
        build: crate::screens::thread_page,
    },
    ScreenShot {
        id: "thread-projects",
        build: crate::screens::thread_projects,
    },
    ScreenShot {
        id: "thread-banners",
        build: crate::screens::thread_banners,
    },
    ScreenShot {
        id: "thread-find",
        build: crate::screens::thread_find,
    },
    ScreenShot {
        id: "thread-timeline",
        build: crate::screens::thread_timeline,
    },
    ScreenShot {
        id: "thread-tools",
        build: crate::screens::thread_tools,
    },
    ScreenShot {
        id: "usage",
        build: crate::screens::usage,
    },
    ScreenShot {
        id: "usage.tokens",
        build: crate::screens::usage_tokens,
    },
    ScreenShot {
        id: "usage.limits",
        build: crate::screens::usage_limits_tab,
    },
    ScreenShot {
        id: "usage-limits",
        build: crate::screens::usage_limits,
    },
    ScreenShot {
        id: "usage-limits-prices",
        build: crate::screens::usage_limits_prices,
    },
    ScreenShot {
        id: "welcome.first",
        build: crate::screens::welcome_first,
    },
    ScreenShot {
        id: "no-projects",
        build: crate::screens::first_start,
    },
    ScreenShot {
        id: "welcome",
        build: crate::screens::welcome,
    },
    ScreenShot {
        id: "welcome.review",
        build: crate::screens::welcome_review,
    },
    ScreenShot {
        id: "agents",
        build: crate::screens::agents,
    },
    ScreenShot {
        id: "agents-team",
        build: crate::screens::agents_team,
    },
    ScreenShot {
        id: "agents-lone",
        build: crate::screens::agents_lone,
    },
    ScreenShot {
        id: "agents-tasks",
        build: crate::screens::agents_tasks,
    },
    ScreenShot {
        id: "agents-new",
        build: crate::screens::agents_new,
    },
    ScreenShot {
        id: "agents-new-picture",
        build: crate::screens::agents_new,
    },
    ScreenShot {
        id: "agents-new-skills",
        build: crate::screens::agents_new_skills,
    },
    ScreenShot {
        id: "agents-new-placement",
        build: crate::screens::agents_new_placement,
    },
    ScreenShot {
        id: "agents-team-settings",
        build: crate::screens::agents_team_settings,
    },
    ScreenShot {
        id: "agents-team-pace",
        build: crate::screens::agents_team_pace,
    },
    ScreenShot {
        id: "agents-new-team",
        build: crate::screens::agents_new_team,
    },
    ScreenShot {
        id: "agents-new-team-advanced",
        build: crate::screens::agents_new_team_advanced,
    },
    ScreenShot {
        id: "agents-new-team-member",
        build: crate::screens::agents_new_team_member,
    },
    ScreenShot {
        id: "agents-overview",
        build: crate::screens::agents_overview,
    },
    ScreenShot {
        id: "agents-overview-agent",
        build: crate::screens::agents_overview_agent,
    },
    ScreenShot {
        id: "agents-rules",
        build: crate::screens::agents_rules,
    },
    ScreenShot {
        id: "agents-rule-line",
        build: crate::screens::agents_rule_line,
    },
    ScreenShot {
        id: "agents-add-member",
        build: crate::screens::agents_add_member,
    },
    ScreenShot {
        id: "agents-rename-team",
        build: crate::screens::agents_rename_team,
    },
    ScreenShot {
        id: "agents-member",
        build: crate::screens::agents_member,
    },
    ScreenShot {
        id: "agents-member-instructions",
        build: crate::screens::agents_member_instructions,
    },
    ScreenShot {
        id: "agents-member-tasks",
        build: crate::screens::agents_member_tasks,
    },
    ScreenShot {
        id: "agents-session",
        build: crate::screens::agents_session,
    },
    ScreenShot {
        id: "agents-new-session",
        build: crate::screens::agents_new_session,
    },
    ScreenShot {
        id: "agents-workflow",
        build: crate::screens::agents_workflow,
    },
    ScreenShot {
        id: "agents-designer",
        build: crate::screens::agents_designer,
    },
    ScreenShot {
        id: "agents-mermaid",
        build: crate::screens::agents_mermaid,
    },
    ScreenShot {
        id: "agents-chat",
        build: crate::screens::agents_chat,
    },
    ScreenShot {
        id: "agents-commands",
        build: crate::screens::agents_commands,
    },
    ScreenShot {
        id: "agents-project-menu",
        build: crate::screens::agents_project_menu,
    },
    ScreenShot {
        id: "agents-working",
        build: crate::screens::agents_working,
    },
    ScreenShot {
        id: "agents-working-open",
        build: crate::screens::agents_working,
    },
    ScreenShot {
        id: "pull-requests.list",
        build: crate::screens::pull_requests_list,
    },
    ScreenShot {
        id: "pull-requests.beside",
        build: crate::screens::pull_requests_beside,
    },
    ScreenShot {
        id: "issues.list",
        build: crate::screens::issues_list,
    },
    ScreenShot {
        id: "issues.full",
        build: crate::screens::issues_full,
    },
    ScreenShot {
        id: "issues.beside",
        build: crate::screens::issues_beside,
    },
    ScreenShot {
        id: "issue.detail",
        build: crate::screens::issue_detail,
    },
    ScreenShot {
        id: "issue.comments",
        build: crate::screens::issue_comments,
    },
    ScreenShot {
        id: "pull-request.summary",
        build: crate::screens::pull_request_summary,
    },
    ScreenShot {
        id: "pull-request.comments",
        build: crate::screens::pull_request_comments,
    },
    ScreenShot {
        id: "pull-request.no-comments",
        build: crate::screens::pull_request_no_comments,
    },
    ScreenShot {
        id: "pull-request.guide",
        build: crate::screens::pull_request_guide,
    },
    ScreenShot {
        id: "pull-request.code",
        build: crate::screens::pull_request_code,
    },
    ScreenShot {
        id: "pull-request.checks",
        build: crate::screens::pull_request_checks,
    },
    ScreenShot {
        id: "pull-request.timeline",
        build: crate::screens::pull_request_timeline,
    },
    ScreenShot {
        id: "thread-panel-empty",
        build: crate::screens::panel_empty,
    },
    ScreenShot {
        id: "thread-browser-connected",
        build: crate::screens::browser_connected,
    },
    ScreenShot {
        id: "thread-browser-connecting",
        build: crate::screens::browser_connecting,
    },
    ScreenShot {
        id: "thread-browser-failed",
        build: crate::screens::browser_failed,
    },
    ScreenShot {
        id: "thread-browser-empty",
        build: crate::screens::browser_empty,
    },
    ScreenShot {
        id: "thread-device-connected",
        build: crate::screens::device_connected,
    },
    ScreenShot {
        id: "thread-device-connecting",
        build: crate::screens::device_connecting,
    },
    ScreenShot {
        id: "thread-device-failed",
        build: crate::screens::device_failed,
    },
    ScreenShot {
        id: "thread-device-list",
        build: crate::screens::device_list,
    },
    ScreenShot {
        id: "thread-device-setup",
        build: crate::screens::device_setup,
    },
    ScreenShot {
        id: "thread-panel-terminal",
        build: crate::screens::panel_terminal,
    },
    ScreenShot {
        id: "thread-panel-diff",
        build: crate::screens::panel_diff,
    },
    ScreenShot {
        id: "thread-panel-diff-split",
        build: crate::screens::panel_diff_split,
    },
    ScreenShot {
        id: "thread-panel-files",
        build: crate::screens::panel_files,
    },
    ScreenShot {
        id: "thread-panel-text",
        build: crate::screens::panel_text,
    },
    ScreenShot {
        id: "thread-panel-table",
        build: crate::screens::panel_table,
    },
    ScreenShot {
        id: "thread-panel-notebook",
        build: crate::screens::panel_notebook,
    },
    ScreenShot {
        id: "thread-panel-picture",
        build: crate::screens::panel_picture,
    },
    ScreenShot {
        id: "thread-panel-document",
        build: crate::screens::panel_document,
    },
    ScreenShot {
        id: "workflows",
        build: crate::screens::workflows,
    },
    ScreenShot {
        id: "workflows-run",
        build: crate::screens::workflows_run,
    },
    ScreenShot {
        id: "workflows-definitions",
        build: crate::screens::workflows_definitions,
    },
];

/// Look a screen up by its id, for the Windows child process and the tests.
pub fn find(id: &str) -> Option<&'static ScreenShot> {
    SCREENSHOTS.iter().find(|screen| screen.id == id)
}

/// What is done in the window before its picture, as lines of the GPUI Kit driver.
pub fn steps(id: &str) -> &'static [&'static str] {
    match id {
        "agents-new-picture" => &["click id:avatar-face"],
        "agents-commands" => &["click label:\"Message the team\"", "type /"],
        "agents-project-menu" => &["click id:chat-project"],
        "agents-working-open" => &["click id:chat-working-more"],
        _ => &[],
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn screen_ids_are_unique_and_findable() {
        let mut ids: Vec<&str> = SCREENSHOTS.iter().map(|screen| screen.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), SCREENSHOTS.len());
        for screen in SCREENSHOTS {
            assert!(!screen.id.is_empty());
            assert!(find(screen.id).is_some());
        }
        assert!(find("shell").is_some());
        assert!(find("missing").is_none());
    }
}
