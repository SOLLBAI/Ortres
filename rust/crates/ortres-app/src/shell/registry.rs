//! Every screen of the native app: folder, route, menu entry, shortcuts and
//! the folder's render function (F5, #4147).
//!
//! Each folder under `src/screens/` exposes `render`, `SCREEN_ID` and
//! `IMPLEMENTED`. F5 creates all folders as placeholders that open the web app
//! on the same page; a later screen issue replaces only its own folder and sets
//! `IMPLEMENTED = true`, without editing this list.

use super::route::Route;
use super::screen::ScreenRender;
use super::titlebar::MenuId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenGroup {
    Chat,
    Settings,
    Agents,
    PullRequests,
    FilesDiffs,
    Tools,
    Usage,
    Misc,
    Utility,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuPlacement {
    Rail,
    RailBottom,
    SettingsNav,
    CommandPalette,
    TitleMenu(MenuId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    pub placement: MenuPlacement,
    pub label: &'static str,
    /// Settings navigation group (`Preferences`, `Agents`, `Code`,
    /// `Connections`, `More`), when `placement` is `SettingsNav`.
    pub group: Option<&'static str>,
}

const fn rail(label: &'static str) -> MenuEntry {
    MenuEntry {
        placement: MenuPlacement::Rail,
        label,
        group: None,
    }
}

const fn rail_bottom(label: &'static str) -> MenuEntry {
    MenuEntry {
        placement: MenuPlacement::RailBottom,
        label,
        group: None,
    }
}

const fn settings_nav(group: &'static str, label: &'static str) -> MenuEntry {
    MenuEntry {
        placement: MenuPlacement::SettingsNav,
        label,
        group: Some(group),
    }
}

const fn command_palette(label: &'static str) -> MenuEntry {
    MenuEntry {
        placement: MenuPlacement::CommandPalette,
        label,
        group: None,
    }
}

const fn title_menu(menu: MenuId, label: &'static str) -> MenuEntry {
    MenuEntry {
        placement: MenuPlacement::TitleMenu(menu),
        label,
        group: None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenSpec {
    pub id: &'static str,
    /// Folder under `src/screens/` (also the module path in `src/screens/`).
    pub slug: &'static str,
    pub title: &'static str,
    pub group: ScreenGroup,
    /// Canonical web route, or `*` for an overlay/dialog with no page of its
    /// own. `<name>` matches one path segment; query and hash are matched by
    /// `screen_for_route` where they select a page.
    pub route: &'static str,
    /// Other web routes that resolve to this screen (split settings pages and
    /// legacy aliases).
    pub extra_routes: &'static [&'static str],
    pub menus: &'static [MenuEntry],
    /// Web keybinding command names owned by this screen.
    pub shortcuts: &'static [&'static str],
    pub render: ScreenRender,
    pub implemented: bool,
}

impl ScreenSpec {
    pub fn folder(&self) -> String {
        format!("src/screens/{}", self.slug)
    }

    pub fn default_route(&self) -> Route {
        if self.route == "*" {
            Route::parse("/")
        } else {
            Route::parse(self.route)
        }
    }
}

macro_rules! screen {
    (
        $id:literal, $group:ident, $group_mod:ident, $module:ident, $slug:literal,
        $title:literal, $route:literal, $extra:expr, $menus:expr, $shortcuts:expr
    ) => {
        ScreenSpec {
            id: $id,
            slug: $slug,
            title: $title,
            group: ScreenGroup::$group,
            route: $route,
            extra_routes: $extra,
            menus: $menus,
            shortcuts: $shortcuts,
            render: crate::screens::$group_mod::$module::render,
            implemented: crate::screens::$group_mod::$module::IMPLEMENTED,
        }
    };
}

/// All screens of #4142, in the plan's order, plus the shell-less utility pages.
pub const SCREENS: &[ScreenSpec] = &[
    // Chat (C1-C14)
    screen!(
        "C1", Chat, chat, timeline, "chat/timeline", "Chat: the timeline", "/",
        &[],
        &[rail("Threads"), title_menu(MenuId::File, "New Thread")],
        &["chat.new", "chat.newLocal", "chat.newWithoutProject"]
    ),
    screen!(
        "C2", Chat, chat, message_box, "chat/message_box", "Chat: the message box",
        "/<environmentId>/<threadId>", &[], &[],
        &[
            "composer.stash", "composer.host", "composer.effort", "composer.mode",
            "composer.workspace", "composer.branch", "composer.previousWorktree"
        ]
    ),
    screen!(
        "C3", Chat, chat, sidebar, "chat/sidebar", "Sidebar: projects and threads",
        "*", &[], &[title_menu(MenuId::View, "Toggle Sidebar")],
        &["sidebar.toggle"]
    ),
    screen!(
        "C4", Chat, chat, approvals, "chat/approvals", "Chat: approvals and questions",
        "/<environmentId>/<threadId>", &[], &[], &[]
    ),
    screen!(
        "C5", Chat, chat, right_panel, "chat/right_panel",
        "Chat: the right panel and its tabs", "/<environmentId>/<threadId>", &[],
        &[], &["rightPanel.toggle", "rightPanel.new", "rightPanel.close"]
    ),
    screen!(
        "C6", Chat, chat, branch_bar, "chat/branch_bar",
        "Chat: branch bar and Git actions", "/<environmentId>/<threadId>", &[],
        &[], &[]
    ),
    screen!(
        "C7", Chat, chat, tool_rows, "chat/tool_rows", "Chat: rows of tool calls",
        "/<environmentId>/<threadId>", &[], &[], &[]
    ),
    screen!(
        "C8", Chat, chat, model_picker, "chat/model_picker",
        "Chat: choosing the model and effort", "/<environmentId>/<threadId>", &[],
        &[], &["modelPicker.toggle"]
    ),
    screen!(
        "C9", Chat, chat, attachments, "chat/attachments",
        "Chat: attachments and the image viewer", "/<environmentId>/<threadId>",
        &[], &[], &[]
    ),
    screen!(
        "C10", Chat, chat, mention_menus, "chat/mention_menus",
        "Chat: the menus for @, $ and /", "/<environmentId>/<threadId>", &[],
        &[], &[]
    ),
    screen!(
        "C11", Chat, chat, queued_messages, "chat/queued_messages",
        "Chat: queued messages and stashed drafts", "/<environmentId>/<threadId>",
        &[], &[], &["composer.stash"]
    ),
    screen!(
        "C12", Chat, chat, thread_details, "chat/thread_details",
        "Chat: thread details", "/<environmentId>/<threadId>", &[], &[],
        &["threadPanel.toggle"]
    ),
    screen!(
        "C13", Chat, chat, find_minimap, "chat/find_minimap",
        "Chat: find in the thread and the minimap", "/<environmentId>/<threadId>",
        &[], &[], &["chat.find"]
    ),
    screen!(
        "C14", Chat, chat, banners, "chat/banners", "Chat: banners",
        "/<environmentId>/<threadId>", &[], &[], &[]
    ),
    // Settings (F8 sample + S1-S25)
    screen!(
        "F8", Settings, settings, general, "settings/general", "General",
        "/settings/general", &[],
        &[
            rail_bottom("Settings"),
            settings_nav("Preferences", "General"),
            command_palette("General")
        ],
        &[]
    ),
    screen!(
        "S1", Settings, settings, providers, "settings/providers", "Providers",
        "/settings/providers", &[],
        &[settings_nav("Agents", "Providers"), command_palette("Providers")],
        &[]
    ),
    screen!(
        "S2", Settings, settings, connections, "settings/connections", "Environments",
        "/settings/connections", &[],
        &[settings_nav("Connections", "Environments"), command_palette("Environments")],
        &[]
    ),
    screen!(
        "S3", Settings, settings, about, "settings/about", "About",
        "/settings/about", &["/settings/open-source-licenses"],
        &[settings_nav("More", "About"), command_palette("About")], &[]
    ),
    screen!(
        "S4", Settings, settings, access, "settings/access", "Sharing & access",
        "/settings/access", &[],
        &[settings_nav("Connections", "Sharing & access"), command_palette("Sharing & access")],
        &[]
    ),
    screen!(
        "S5", Settings, settings, agent_profiles, "settings/agent_profiles",
        "Agent profiles", "/settings/agent-profiles", &[],
        &[
            settings_nav("Agents", "Agent profiles"),
            command_palette("Agent profiles")
        ],
        &[]
    ),
    screen!(
        "S6", Settings, settings, appearance, "settings/appearance", "Appearance",
        "/settings/appearance", &[],
        &[settings_nav("Preferences", "Appearance"), command_palette("Appearance")],
        &["theme.select", "appearance.cycle"]
    ),
    screen!(
        "S7", Settings, settings, themes, "settings/themes", "Themes",
        "/settings/appearance", &[], &[command_palette("Themes")],
        &["themeEditor.toggle"]
    ),
    screen!(
        "S8", Settings, settings, archived, "settings/archived", "Archive",
        "/settings/archived", &[],
        &[settings_nav("More", "Archive"), command_palette("Archive")], &[]
    ),
    screen!(
        "S9", Settings, settings, browser, "settings/browser", "Browser",
        "/settings/browser", &[],
        &[settings_nav("Agents", "Browser"), command_palette("Browser")], &[]
    ),
    screen!(
        "S10", Settings, settings, chat_threads, "settings/chat_threads",
        "Chat and threads", "/settings/chat", &["/settings/threads"],
        &[
            settings_nav("Preferences", "Chat"),
            settings_nav("Agents", "Threads"),
            command_palette("Chat")
        ],
        &[]
    ),
    screen!(
        "S11", Settings, settings, devices, "settings/devices", "Devices",
        "/settings/devices", &[],
        &[settings_nav("Agents", "Devices"), command_palette("Devices")], &[]
    ),
    screen!(
        "S12", Settings, settings, diagnostics, "settings/diagnostics", "Diagnostics",
        "/settings/diagnostics", &[], &[command_palette("Diagnostics")], &[]
    ),
    screen!(
        "S13", Settings, settings, diffs_worktrees, "settings/diffs_worktrees",
        "Diffs & pull requests", "/settings/diffs", &["/settings/worktrees"],
        &[
            settings_nav("Preferences", "Diffs & pull requests"),
            settings_nav("Code", "Worktrees"),
            command_palette("Diffs & pull requests")
        ],
        &[]
    ),
    screen!(
        "S14", Settings, settings, local_models, "settings/local_models", "Inference",
        "/settings/inference", &[],
        &[settings_nav("Agents", "Inference"), command_palette("Inference")], &[]
    ),
    screen!(
        "S15", Settings, settings, integrations, "settings/integrations",
        "Integrations", "/settings/integrations", &[],
        &[command_palette("Integrations")], &[]
    ),
    screen!(
        "S16", Settings, settings, keybindings, "settings/keybindings", "Keybindings",
        "/settings/keybindings", &[],
        &[
            settings_nav("Preferences", "Keybindings"),
            title_menu(MenuId::Help, "Keyboard Shortcuts"),
            command_palette("Keybindings")
        ],
        &[]
    ),
    screen!(
        "S17", Settings, settings, labs_beta, "settings/labs_beta", "Labs",
        "/settings/labs", &[],
        &[settings_nav("More", "Labs"), command_palette("Labs")], &[]
    ),
    screen!(
        "S18", Settings, settings, storage_maintenance, "settings/storage_maintenance",
        "Maintenance", "/settings/maintenance", &[],
        &[settings_nav("More", "Maintenance"), command_palette("Maintenance")], &[]
    ),
    screen!(
        "S19", Settings, settings, projects, "settings/projects", "Projects",
        "/settings/projects", &[],
        &[settings_nav("Code", "Projects"), command_palette("Projects")], &[]
    ),
    screen!(
        "S20", Settings, settings, scheduled_tasks, "settings/scheduled_tasks",
        "Scheduled tasks", "/settings/scheduled-tasks", &[],
        &[settings_nav("Agents", "Scheduled tasks"), command_palette("Scheduled tasks")],
        &[]
    ),
    screen!(
        "S21", Settings, settings, secrets, "settings/secrets", "Secrets",
        "/settings/secrets", &[],
        &[settings_nav("Connections", "Secrets"), command_palette("Secrets")], &[]
    ),
    screen!(
        "S22", Settings, settings, skills, "settings/skills", "Skills & MCP",
        "/settings/skills", &[],
        &[settings_nav("Agents", "Skills & MCP"), command_palette("Skills & MCP")],
        &[]
    ),
    screen!(
        "S23", Settings, settings, snap_shot, "settings/snap_shot", "SnapShots",
        "/settings/snap-shot", &[],
        &[settings_nav("Preferences", "SnapShots"), command_palette("SnapShots")], &[]
    ),
    screen!(
        "S24", Settings, settings, source_control, "settings/source_control",
        "Source control & issues", "/settings/source-control", &[],
        &[
            settings_nav("Code", "Source control & issues"),
            command_palette("Source control & issues")
        ],
        &[]
    ),
    screen!(
        "S25", Settings, settings, voice, "settings/voice", "Voice",
        "/settings/voice", &[],
        &[settings_nav("Preferences", "Voice"), command_palette("Voice")], &[]
    ),
    // Agents (A1-A10)
    screen!(
        "A1", Agents, agents, list, "agents/list", "Agents", "/agents", &[],
        &[rail("Agents"), command_palette("Agents")], &[]
    ),
    screen!(
        "A2", Agents, agents, canvas, "agents/canvas", "Agents: the canvas",
        "/agents", &[], &[], &[]
    ),
    screen!(
        "A3", Agents, agents, team_chat, "agents/team_chat", "Agents: team chat",
        "/agents", &[], &[], &[]
    ),
    screen!(
        "A4", Agents, agents, tasks, "agents/tasks", "Agents: tasks of a team",
        "/agents", &[], &[], &[]
    ),
    screen!(
        "A5", Agents, agents, rules, "agents/rules", "Agents: rules of a team",
        "/agents", &[], &[], &[]
    ),
    screen!(
        "A6", Agents, agents, edit_agent, "agents/edit_agent",
        "Agents: create and edit an agent", "/agents/new", &[], &[], &[]
    ),
    screen!(
        "A7", Agents, agents, edit_team, "agents/edit_team",
        "Agents: create and edit a team", "/agents/new", &[], &[], &[]
    ),
    screen!(
        "A8", Agents, agents, member_settings, "agents/member_settings",
        "Agents: settings of a member", "/agents", &[], &[], &[]
    ),
    screen!(
        "A9", Agents, agents, team_settings, "agents/team_settings",
        "Agents: settings of a team and its manager",
        "/agents/teams/<groupId>/settings", &[], &[], &[]
    ),
    screen!(
        "A10", Agents, agents, overview_sessions, "agents/overview_sessions",
        "Agents: overview and sessions of a team", "/agents", &[], &[], &[]
    ),
    // Pull requests and issues (P1-P10)
    screen!(
        "P1", PullRequests, pull_requests, one, "pull_requests/one",
        "Pull requests: one pull request", "/pull-requests", &[], &[],
        &["pullRequest.copyNumber"]
    ),
    screen!(
        "P2", PullRequests, pull_requests, review, "pull_requests/review",
        "Pull requests: review code", "/pull-requests", &[], &[], &[]
    ),
    screen!(
        "P3", PullRequests, pull_requests, list, "pull_requests/list",
        "Pull requests", "/pull-requests", &[],
        &[rail("Pull requests and issues"), command_palette("Pull requests")], &[]
    ),
    screen!(
        "P4", PullRequests, pull_requests, timeline, "pull_requests/timeline",
        "Pull requests: timeline", "/pull-requests", &[], &[], &[]
    ),
    screen!(
        "P5", PullRequests, pull_requests, checks, "pull_requests/checks",
        "Pull requests: checks and actions", "/pull-requests", &[], &[], &[]
    ),
    screen!(
        "P6", PullRequests, pull_requests, comments, "pull_requests/comments",
        "Pull requests: comments", "/pull-requests", &[], &[], &[]
    ),
    screen!(
        "P7", PullRequests, pull_requests, guide, "pull_requests/guide",
        "Pull requests: guide", "/pull-requests", &[], &[], &[]
    ),
    screen!(
        "P8", PullRequests, pull_requests, metadata, "pull_requests/metadata",
        "Pull requests: reviewers, labels and base", "/pull-requests", &[], &[],
        &[]
    ),
    screen!(
        "P9", PullRequests, pull_requests, issues_list, "pull_requests/issues_list",
        "Issues", "/issues", &[], &[command_palette("Issues")], &[]
    ),
    screen!(
        "P10", PullRequests, pull_requests, issue, "pull_requests/issue",
        "Issues: one issue", "/issues", &[], &[], &[]
    ),
    // Files and diffs (D1-D8)
    screen!(
        "D1", FilesDiffs, files_diffs, diff_viewer, "files_diffs/diff_viewer",
        "Diffs: the viewer", "/<environmentId>/<threadId>", &[], &[],
        &["diff.toggle"]
    ),
    screen!(
        "D2", FilesDiffs, files_diffs, text_code, "files_diffs/text_code",
        "Files: the text and code viewer", "/<environmentId>/<threadId>", &[],
        &[], &[]
    ),
    screen!(
        "D3", FilesDiffs, files_diffs, tree, "files_diffs/tree", "Files: the tree",
        "/<environmentId>/<threadId>", &[], &[], &[]
    ),
    screen!(
        "D4", FilesDiffs, files_diffs, file_list_comments,
        "files_diffs/file_list_comments", "Diffs: list of files and comments",
        "/<environmentId>/<threadId>", &[], &[], &[]
    ),
    screen!(
        "D5", FilesDiffs, files_diffs, media, "files_diffs/media",
        "Files: pictures, sound and video", "/<environmentId>/<threadId>", &[],
        &[], &[]
    ),
    screen!(
        "D6", FilesDiffs, files_diffs, tables_notebooks, "files_diffs/tables_notebooks",
        "Files: tables and notebooks", "/<environmentId>/<threadId>", &[], &[],
        &[]
    ),
    screen!(
        "D7", FilesDiffs, files_diffs, pdf_office, "files_diffs/pdf_office",
        "Files: PDF and Office", "/<environmentId>/<threadId>", &[], &[], &[]
    ),
    screen!(
        "D8", FilesDiffs, files_diffs, search_file_picker,
        "files_diffs/search_file_picker", "Files: search in files and the file picker",
        "/<environmentId>/<threadId>", &[], &[],
        &["filePicker.toggle", "projectSearch.toggle"]
    ),
    // Terminal, browser, voice, workflows and pairing (T1-T10)
    screen!(
        "T1", Tools, tools, terminal, "tools/terminal", "Terminal",
        "/<environmentId>/<threadId>", &[],
        &[
            title_menu(MenuId::Terminal, "New Terminal"),
            title_menu(MenuId::Terminal, "Toggle Terminal"),
            title_menu(MenuId::Terminal, "Split Terminal"),
            title_menu(MenuId::Terminal, "Split Terminal Vertically")
        ],
        &["terminal.toggle", "terminal.new", "terminal.split", "terminal.splitVertical", "terminal.close"]
    ),
    screen!(
        "T2", Tools, tools, browser, "tools/browser", "Browser panel",
        "/<environmentId>/<threadId>", &[], &[],
        &[
            "preview.toggle", "preview.refresh", "preview.focusUrl",
            "preview.zoomIn", "preview.zoomOut", "preview.resetZoom", "preview.find"
        ]
    ),
    screen!(
        "T3", Tools, tools, device, "tools/device", "Device panel",
        "/<environmentId>/<threadId>", &[], &[], &[]
    ),
    screen!(
        "T4", Tools, tools, voice_input, "tools/voice_input", "Voice input",
        "/<environmentId>/<threadId>", &[], &[], &["composer.dictation"]
    ),
    screen!(
        "T5", Tools, tools, workflow_run, "tools/workflow_run",
        "Workflows: the run and its steps", "/workflows", &[], &[], &[]
    ),
    screen!(
        "T6", Tools, tools, mcp_views, "tools/mcp_views",
        "Interactive views of MCP servers", "/<environmentId>/<threadId>", &[],
        &[], &[]
    ),
    screen!(
        "T7", Tools, tools, pairing_connect, "tools/pairing_connect",
        "Pairing & Connect", "/pair", &[], &[command_palette("Pairing & Connect")],
        &[]
    ),
    screen!(
        "T8", Tools, tools, workflows_list, "tools/workflows_list",
        "Workflows", "/workflows", &[], &[], &[]
    ),
    screen!(
        "T9", Tools, tools, thread_servers, "tools/thread_servers",
        "Chat: servers of a thread", "/<environmentId>/<threadId>", &[], &[],
        &[]
    ),
    screen!(
        "T10", Tools, tools, project_scripts, "tools/project_scripts",
        "Project scripts", "/<environmentId>/<threadId>", &[], &[], &[]
    ),
    // Usage and smaller screens (U1-U11)
    screen!(
        "U1", Usage, usage, page, "usage/page", "Usage", "/usage", &[],
        &[rail("Usage"), command_palette("Usage")], &["usage.open"]
    ),
    screen!(
        "U2", Usage, usage, limits_prices, "usage/limits_prices",
        "Usage: limits and prices", "/usage", &[], &[], &[]
    ),
    screen!(
        "U3", Misc, misc, marketplace, "misc/marketplace", "Marketplace",
        "/marketplace", &[], &[rail("Marketplace"), command_palette("Marketplace")],
        &[]
    ),
    screen!(
        "U4", Misc, misc, welcome, "misc/welcome", "Welcome", "/welcome", &[],
        &[], &[]
    ),
    screen!(
        "U5", Misc, misc, command_palette, "misc/command_palette", "Command palette",
        "*", &[],
        &[
            title_menu(MenuId::View, "Command Palette…"),
            title_menu(MenuId::Help, "Command Palette")
        ],
        &["commandPalette.toggle", "filePicker.toggle", "projectSearch.toggle"]
    ),
    screen!(
        "U6", Misc, misc, notifications, "misc/notifications", "Notifications",
        "*", &[], &[], &[]
    ),
    screen!(
        "U7", Misc, misc, add_project, "misc/add_project", "Adding a project",
        "/settings/projects", &[], &[title_menu(MenuId::File, "Add Project…")], &[]
    ),
    screen!(
        "U8", Misc, misc, updates, "misc/updates", "Updates", "*", &[],
        &[command_palette("Updates")], &[]
    ),
    screen!(
        "U9", Misc, misc, snooze, "misc/snooze", "Snoozing at an own time", "*",
        &[], &[], &[]
    ),
    screen!(
        "U10", Misc, misc, worktrees, "misc/worktrees",
        "Worktrees: several at once and the base branch", "*", &[],
        &[command_palette("Worktrees")], &[]
    ),
    screen!(
        "U11", Misc, misc, related_threads, "misc/related_threads",
        "Related threads and automations", "/<environmentId>/<threadId>", &[],
        &[], &[]
    ),
    // Shell-less utility pages
    screen!(
        "UT1", Utility, utility, connect, "utility/connect", "Connect", "/connect",
        &[], &[], &[]
    ),
    screen!(
        "UT2", Utility, utility, connect_agent, "utility/connect_agent",
        "Connect agent", "/connect-agent", &[], &[], &[]
    ),
    screen!(
        "UT3", Utility, utility, approve_agent, "utility/approve_agent",
        "Approve agent", "/approve-agent", &[], &[], &[]
    ),
    screen!(
        "UT4", Utility, utility, guest, "utility/guest", "Guest", "/guest", &[],
        &[], &[]
    ),
];

pub fn screen_by_id(id: &str) -> Option<&'static ScreenSpec> {
    SCREENS.iter().find(|screen| screen.id == id)
}

pub fn screen_by_slug(slug: &str) -> Option<&'static ScreenSpec> {
    SCREENS.iter().find(|screen| screen.slug == slug)
}

/// The screen whose folder renders a web address. Dynamic chat routes belong
/// to C1 (the timeline); `/pull-requests` is the list unless a pull request is
/// selected, `/issues` is the list unless an issue is selected, and
/// `/workflows` is the list unless a run is open.
pub fn screen_for_route(route: &Route) -> Option<&'static ScreenSpec> {
    let route = route.canonicalized();
    let pathname = route.pathname();
    match pathname {
        "/pull-requests" => {
            let selected = route.has_query_key("selectedUrl")
                || route.has_query_key("number")
                || route.has_query_key("selectedProjectId");
            return screen_by_id(if selected { "P1" } else { "P3" });
        }
        "/issues" => {
            let selected = route.has_query_key("key") || route.has_query_key("tracker");
            return screen_by_id(if selected { "P10" } else { "P9" });
        }
        "/workflows" => {
            return screen_by_id(if route.has_query_key("run") { "T5" } else { "T8" });
        }
        _ => {}
    }
    if route.is_chat_pathname() {
        return screen_by_id("C1");
    }
    for screen in SCREENS {
        if screen.route != "*" && route_matches(screen.route, pathname) {
            return Some(screen);
        }
    }
    for screen in SCREENS {
        if screen.extra_routes.iter().any(|pattern| route_matches(pattern, pathname)) {
            return Some(screen);
        }
    }
    None
}

/// Match a route pattern segment by segment. A `<name>` segment matches any
/// non-empty segment; all other segments must be equal.
pub fn route_matches(pattern: &str, pathname: &str) -> bool {
    if pattern == pathname {
        return true;
    }
    let pattern_segments: Vec<&str> = pattern.split('/').collect();
    let path_segments: Vec<&str> = pathname.split('/').collect();
    if pattern_segments.len() != path_segments.len() {
        return false;
    }
    pattern_segments
        .iter()
        .zip(path_segments.iter())
        .all(|(pattern, segment)| {
            if pattern.starts_with('<') && pattern.ends_with('>') {
                !segment.is_empty()
            } else {
                pattern == segment
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::shortcuts::{binding_for_command, DEFAULT_SHORTCUTS};
    use std::path::Path;

    fn screens_in_group(group: ScreenGroup) -> usize {
        SCREENS.iter().filter(|screen| screen.group == group).count()
    }

    #[test]
    fn every_planned_screen_has_an_entry() {
        assert_eq!(screens_in_group(ScreenGroup::Chat), 14);
        assert_eq!(screens_in_group(ScreenGroup::Settings), 26);
        assert_eq!(screens_in_group(ScreenGroup::Agents), 10);
        assert_eq!(screens_in_group(ScreenGroup::PullRequests), 10);
        assert_eq!(screens_in_group(ScreenGroup::FilesDiffs), 8);
        assert_eq!(screens_in_group(ScreenGroup::Tools), 10);
        assert_eq!(screens_in_group(ScreenGroup::Usage), 2);
        assert_eq!(screens_in_group(ScreenGroup::Misc), 9);
        assert_eq!(screens_in_group(ScreenGroup::Utility), 4);
        assert_eq!(SCREENS.len(), 93);
    }

    #[test]
    fn ids_slugs_and_routes_are_well_formed() {
        let mut ids = std::collections::BTreeSet::new();
        let mut slugs = std::collections::BTreeSet::new();
        for screen in SCREENS {
            assert!(ids.insert(screen.id), "duplicate id {}", screen.id);
            assert!(slugs.insert(screen.slug), "duplicate slug {}", screen.slug);
            assert!(!screen.title.is_empty(), "{} needs a title", screen.id);
            assert!(
                screen.route == "*" || screen.route.starts_with('/'),
                "{} route must be a path or *",
                screen.id
            );
            for pattern in screen.extra_routes {
                assert!(pattern.starts_with('/'), "{} extra route", screen.id);
            }
        }
        for id in ["C1", "S1", "S25", "F8", "A10", "P10", "D8", "T10", "U11", "UT1"] {
            assert!(screen_by_id(id).is_some(), "missing {id}");
        }
    }

    #[test]
    fn every_screen_folder_exists() {
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        for screen in SCREENS {
            let folder = Path::new(manifest_dir).join(screen.folder());
            assert!(
                folder.join("mod.rs").is_file(),
                "{} needs {} / mod.rs",
                screen.id,
                screen.folder()
            );
        }
    }

    #[test]
    fn every_shortcut_command_has_a_default_binding() {
        for screen in SCREENS {
            for command in screen.shortcuts {
                assert!(
                    binding_for_command(command).is_some(),
                    "{} names unknown shortcut command {command}",
                    screen.id
                );
            }
        }
        for binding in DEFAULT_SHORTCUTS {
            assert!(!binding.command.is_empty());
        }
    }

    #[test]
    fn routes_resolve_to_the_right_screen() {
        assert_eq!(screen_for_route(&Route::parse("/")).unwrap().id, "C1");
        assert_eq!(screen_for_route(&Route::parse("/env/thread")).unwrap().id, "C1");
        assert_eq!(screen_for_route(&Route::parse("/draft/d1")).unwrap().id, "C1");
        assert_eq!(screen_for_route(&Route::parse("/settings")).unwrap().id, "F8");
        assert_eq!(
            screen_for_route(&Route::parse("/settings/general")).unwrap().id,
            "F8"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/settings/providers")).unwrap().id,
            "S1"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/settings/threads")).unwrap().id,
            "S10"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/settings/worktrees")).unwrap().id,
            "S13"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/settings/open-source-licenses"))
                .unwrap()
                .id,
            "S3"
        );
        assert_eq!(screen_for_route(&Route::parse("/agents")).unwrap().id, "A1");
        assert_eq!(
            screen_for_route(&Route::parse("/agents/teams/t1/settings"))
                .unwrap()
                .id,
            "A9"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/pull-requests")).unwrap().id,
            "P3"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/pull-requests?selectedUrl=https%3A%2F%2Fexample.test%2F1"))
                .unwrap()
                .id,
            "P1"
        );
        assert_eq!(screen_for_route(&Route::parse("/issues")).unwrap().id, "P9");
        assert_eq!(
            screen_for_route(&Route::parse("/issues?key=acme-1")).unwrap().id,
            "P10"
        );
        assert_eq!(screen_for_route(&Route::parse("/usage")).unwrap().id, "U1");
        assert_eq!(
            screen_for_route(&Route::parse("/marketplace")).unwrap().id,
            "U3"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/workflows")).unwrap().id,
            "T8"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/workflows?run=r1")).unwrap().id,
            "T5"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/pair")).unwrap().id,
            "T7"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/connect")).unwrap().id,
            "UT1"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/approve-agent")).unwrap().id,
            "UT3"
        );
    }

    #[test]
    fn source_control_pages_have_nav_groups() {
        let screens: Vec<&MenuEntry> = SCREENS
            .iter()
            .flat_map(|screen| screen.menus.iter())
            .collect();
        assert!(screens.iter().any(|entry| {
            entry.placement == MenuPlacement::SettingsNav
                && entry.group == Some("Preferences")
                && entry.label == "General"
        }));
        assert!(screens.iter().any(|entry| {
            entry.placement == MenuPlacement::RailBottom && entry.label == "Settings"
        }));
        assert!(screens.iter().any(|entry| {
            entry.placement == MenuPlacement::TitleMenu(MenuId::Terminal)
                && entry.label == "Split Terminal Vertically"
        }));
    }

    #[test]
    fn route_patterns_match_one_segment_parameters() {
        assert!(route_matches("/agents/teams/<groupId>/settings", "/agents/teams/t1/settings"));
        assert!(!route_matches("/agents/teams/<groupId>/settings", "/agents/teams/t1/other"));
        assert!(route_matches(
            "/<environmentId>/<threadId>",
            "/env-1/thread-2"
        ));
        assert!(!route_matches("/<environmentId>/<threadId>", "/env-1"));
        assert!(route_matches("/settings/about", "/settings/about"));
    }
}
