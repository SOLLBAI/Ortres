//! Every screen of the native app: folder, route, menu entry, shortcuts and
//! the folder's render function (F5, #4147).
//!
//! Each folder under `src/screens/` (or `src/shell/` for the sidebar, palette,
//! notifications and updates) exposes `render`, `SCREEN_ID` and `IMPLEMENTED`. F5 creates all folders as placeholders that open the web app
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

#[derive(Clone, Copy, Debug)]
pub struct ScreenSpec {
    pub id: &'static str,
    /// Folder under `src/screens/` (or `src/shell/` for shell overlays), matching the issue Where path.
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
        if self.slug.starts_with("shell/") || self.slug.starts_with("screens/") {
            format!("src/{}", self.slug)
        } else {
            format!("src/screens/{}", self.slug)
        }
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
        $id:literal, $group:ident, $($path:ident)::+, $slug:literal,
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
            render: $($path)::+::render,
            implemented: $($path)::+::IMPLEMENTED,
        }
    };
}

/// All screens of #4142, in the plan's order, plus the shell-less utility pages.
pub const SCREENS: &[ScreenSpec] = &[
    // Chat (C1-C14)
    screen!(
        "C1",
        Chat,
        crate::screens::thread::timeline,
        "screens/thread/timeline",
        "Chat: the timeline",
        "/",
        &[],
        &[rail("Threads"), title_menu(MenuId::File, "New Thread")],
        &["chat.new", "chat.newLocal", "chat.newWithoutProject"]
    ),
    screen!(
        "C2",
        Chat,
        crate::screens::thread::composer,
        "screens/thread/composer",
        "Chat: the message box",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[
            "composer.stash",
            "composer.host",
            "composer.effort",
            "composer.mode",
            "composer.workspace",
            "composer.branch",
            "composer.previousWorktree"
        ]
    ),
    screen!(
        "C3",
        Chat,
        crate::shell::sidebar,
        "shell/sidebar",
        "Sidebar: projects and threads",
        "*",
        &[],
        &[title_menu(MenuId::View, "Toggle Sidebar")],
        &["sidebar.toggle"]
    ),
    screen!(
        "C4",
        Chat,
        crate::screens::thread::requests,
        "screens/thread/requests",
        "Chat: approvals and questions",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "C5",
        Chat,
        crate::screens::thread::panel,
        "screens/thread/panel",
        "Chat: the right panel and its tabs",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &["rightPanel.toggle", "rightPanel.new", "rightPanel.close"]
    ),
    screen!(
        "C6",
        Chat,
        crate::screens::thread::git,
        "screens/thread/git",
        "Chat: branch bar and Git actions",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "C7",
        Chat,
        crate::screens::thread::timeline::tools,
        "screens/thread/timeline/tools",
        "Chat: rows of tool calls",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "C8",
        Chat,
        crate::screens::thread::composer::model,
        "screens/thread/composer/model",
        "Chat: choosing the model and effort",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &["modelPicker.toggle"]
    ),
    screen!(
        "C9",
        Chat,
        crate::screens::thread::attachments,
        "screens/thread/attachments",
        "Chat: attachments and the image viewer",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "C10",
        Chat,
        crate::screens::thread::composer::menu,
        "screens/thread/composer/menu",
        "Chat: the menus for @, $ and /",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "C11",
        Chat,
        crate::screens::thread::queue,
        "screens/thread/queue",
        "Chat: queued messages and stashed drafts",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &["composer.stash"]
    ),
    screen!(
        "C12",
        Chat,
        crate::screens::thread::panel::details,
        "screens/thread/panel/details",
        "Chat: thread details",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &["threadPanel.toggle"]
    ),
    screen!(
        "C13",
        Chat,
        crate::screens::thread::find,
        "screens/thread/find",
        "Chat: find in the thread and the minimap",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &["chat.find"]
    ),
    screen!(
        "C14",
        Chat,
        crate::screens::thread::banners,
        "screens/thread/banners",
        "Chat: banners",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    // Settings (F8 sample + S1-S25)
    screen!(
        "F8",
        Settings,
        crate::screens::settings::general,
        "screens/settings/general",
        "General",
        "/settings/general",
        &[],
        &[
            rail_bottom("Settings"),
            settings_nav("Preferences", "General"),
            command_palette("General")
        ],
        &[]
    ),
    screen!(
        "S1",
        Settings,
        crate::screens::settings::providers,
        "screens/settings/providers",
        "Providers",
        "/settings/providers",
        &[],
        &[
            settings_nav("Agents", "Providers"),
            command_palette("Providers")
        ],
        &[]
    ),
    screen!(
        "S2",
        Settings,
        crate::screens::settings::connections,
        "screens/settings/connections",
        "Environments",
        "/settings/connections",
        &[],
        &[
            settings_nav("Connections", "Environments"),
            command_palette("Environments")
        ],
        &[]
    ),
    screen!(
        "S3",
        Settings,
        crate::screens::settings::about,
        "screens/settings/about",
        "About",
        "/settings/about",
        &["/settings/open-source-licenses"],
        &[settings_nav("More", "About"), command_palette("About")],
        &[]
    ),
    screen!(
        "S4",
        Settings,
        crate::screens::settings::access,
        "screens/settings/access",
        "Sharing & access",
        "/settings/access",
        &[],
        &[
            settings_nav("Connections", "Sharing & access"),
            command_palette("Sharing & access")
        ],
        &[]
    ),
    screen!(
        "S5",
        Settings,
        crate::screens::settings::agent_profiles,
        "screens/settings/agent_profiles",
        "Agent profiles",
        "/settings/agent-profiles",
        &[],
        &[
            settings_nav("Agents", "Agent profiles"),
            command_palette("Agent profiles")
        ],
        &[]
    ),
    screen!(
        "S6",
        Settings,
        crate::screens::settings::appearance,
        "screens/settings/appearance",
        "Appearance",
        "/settings/appearance",
        &[],
        &[
            settings_nav("Preferences", "Appearance"),
            command_palette("Appearance")
        ],
        &["theme.select", "appearance.cycle"]
    ),
    screen!(
        "S7",
        Settings,
        crate::screens::settings::themes,
        "screens/settings/themes",
        "Themes",
        "/settings/appearance",
        &[],
        &[command_palette("Themes")],
        &["themeEditor.toggle"]
    ),
    screen!(
        "S8",
        Settings,
        crate::screens::settings::archived,
        "screens/settings/archived",
        "Archive",
        "/settings/archived",
        &[],
        &[settings_nav("More", "Archive"), command_palette("Archive")],
        &[]
    ),
    screen!(
        "S9",
        Settings,
        crate::screens::settings::browser,
        "screens/settings/browser",
        "Browser",
        "/settings/browser",
        &[],
        &[
            settings_nav("Agents", "Browser"),
            command_palette("Browser")
        ],
        &[]
    ),
    screen!(
        "S10",
        Settings,
        crate::screens::settings::chat,
        "screens/settings/chat",
        "Chat and threads",
        "/settings/chat",
        &["/settings/threads"],
        &[
            settings_nav("Preferences", "Chat"),
            settings_nav("Agents", "Threads"),
            command_palette("Chat")
        ],
        &[]
    ),
    screen!(
        "S11",
        Settings,
        crate::screens::settings::devices,
        "screens/settings/devices",
        "Devices",
        "/settings/devices",
        &[],
        &[
            settings_nav("Agents", "Devices"),
            command_palette("Devices")
        ],
        &[]
    ),
    screen!(
        "S12",
        Settings,
        crate::screens::settings::diagnostics,
        "screens/settings/diagnostics",
        "Diagnostics",
        "/settings/diagnostics",
        &[],
        &[command_palette("Diagnostics")],
        &[]
    ),
    screen!(
        "S13",
        Settings,
        crate::screens::settings::diffs,
        "screens/settings/diffs",
        "Diffs & pull requests",
        "/settings/diffs",
        &["/settings/worktrees"],
        &[
            settings_nav("Preferences", "Diffs & pull requests"),
            settings_nav("Code", "Worktrees"),
            command_palette("Diffs & pull requests")
        ],
        &[]
    ),
    screen!(
        "S14",
        Settings,
        crate::screens::settings::inference,
        "screens/settings/inference",
        "Inference",
        "/settings/inference",
        &[],
        &[
            settings_nav("Agents", "Inference"),
            command_palette("Inference")
        ],
        &[]
    ),
    screen!(
        "S15",
        Settings,
        crate::screens::settings::integrations,
        "screens/settings/integrations",
        "Integrations",
        "/settings/integrations",
        &[],
        &[command_palette("Integrations")],
        &[]
    ),
    screen!(
        "S16",
        Settings,
        crate::screens::settings::keybindings,
        "screens/settings/keybindings",
        "Keybindings",
        "/settings/keybindings",
        &[],
        &[
            settings_nav("Preferences", "Keybindings"),
            title_menu(MenuId::Help, "Keyboard Shortcuts"),
            command_palette("Keybindings")
        ],
        &[]
    ),
    screen!(
        "S17",
        Settings,
        crate::screens::settings::labs,
        "screens/settings/labs",
        "Labs",
        "/settings/labs",
        &[],
        &[settings_nav("More", "Labs"), command_palette("Labs")],
        &[]
    ),
    screen!(
        "S18",
        Settings,
        crate::screens::settings::storage,
        "screens/settings/storage",
        "Maintenance",
        "/settings/maintenance",
        &[],
        &[
            settings_nav("More", "Maintenance"),
            command_palette("Maintenance")
        ],
        &[]
    ),
    screen!(
        "S19",
        Settings,
        crate::screens::settings::projects,
        "screens/settings/projects",
        "Projects",
        "/settings/projects",
        &[],
        &[
            settings_nav("Code", "Projects"),
            command_palette("Projects")
        ],
        &[]
    ),
    screen!(
        "S20",
        Settings,
        crate::screens::settings::scheduled_tasks,
        "screens/settings/scheduled_tasks",
        "Scheduled tasks",
        "/settings/scheduled-tasks",
        &[],
        &[
            settings_nav("Agents", "Scheduled tasks"),
            command_palette("Scheduled tasks")
        ],
        &[]
    ),
    screen!(
        "S21",
        Settings,
        crate::screens::settings::secrets,
        "screens/settings/secrets",
        "Secrets",
        "/settings/secrets",
        &[],
        &[
            settings_nav("Connections", "Secrets"),
            command_palette("Secrets")
        ],
        &[]
    ),
    screen!(
        "S22",
        Settings,
        crate::screens::settings::skills,
        "screens/settings/skills",
        "Skills & MCP",
        "/settings/skills",
        &[],
        &[
            settings_nav("Agents", "Skills & MCP"),
            command_palette("Skills & MCP")
        ],
        &[]
    ),
    screen!(
        "S23",
        Settings,
        crate::screens::settings::snap_shot,
        "screens/settings/snap_shot",
        "SnapShots",
        "/settings/snap-shot",
        &[],
        &[
            settings_nav("Preferences", "SnapShots"),
            command_palette("SnapShots")
        ],
        &[]
    ),
    screen!(
        "S24",
        Settings,
        crate::screens::settings::source_control,
        "screens/settings/source_control",
        "Source control & issues",
        "/settings/source-control",
        &[],
        &[
            settings_nav("Code", "Source control & issues"),
            command_palette("Source control & issues")
        ],
        &[]
    ),
    screen!(
        "S25",
        Settings,
        crate::screens::settings::voice,
        "screens/settings/voice",
        "Voice",
        "/settings/voice",
        &[],
        &[
            settings_nav("Preferences", "Voice"),
            command_palette("Voice")
        ],
        &[]
    ),
    // Agents (A1-A10)
    screen!(
        "A1",
        Agents,
        crate::screens::agents,
        "screens/agents",
        "Agents",
        "/agents",
        &[],
        &[rail("Agents"), command_palette("Agents")],
        &[]
    ),
    screen!(
        "A2",
        Agents,
        crate::screens::agents::canvas,
        "screens/agents/canvas",
        "Agents: the canvas",
        "/agents",
        &[],
        &[],
        &[]
    ),
    screen!(
        "A3",
        Agents,
        crate::screens::agents::chat,
        "screens/agents/chat",
        "Agents: team chat",
        "/agents",
        &[],
        &[],
        &[]
    ),
    screen!(
        "A4",
        Agents,
        crate::screens::agents::tasks,
        "screens/agents/tasks",
        "Agents: tasks of a team",
        "/agents",
        &[],
        &[],
        &[]
    ),
    screen!(
        "A5",
        Agents,
        crate::screens::agents::rules,
        "screens/agents/rules",
        "Agents: rules of a team",
        "/agents",
        &[],
        &[],
        &[]
    ),
    screen!(
        "A6",
        Agents,
        crate::screens::agents::edit,
        "screens/agents/edit",
        "Agents: create and edit an agent",
        "/agents/new",
        &[],
        &[],
        &[]
    ),
    screen!(
        "A7",
        Agents,
        crate::screens::agents::team_edit,
        "screens/agents/team_edit",
        "Agents: create and edit a team",
        "/agents/new",
        &[],
        &[],
        &[]
    ),
    screen!(
        "A8",
        Agents,
        crate::screens::agents::member,
        "screens/agents/member",
        "Agents: settings of a member",
        "/agents",
        &[],
        &[],
        &[]
    ),
    screen!(
        "A9",
        Agents,
        crate::screens::agents::team_settings,
        "screens/agents/team_settings",
        "Agents: settings of a team and its manager",
        "/agents/teams/<groupId>/settings",
        &[],
        &[],
        &[]
    ),
    screen!(
        "A10",
        Agents,
        crate::screens::agents::overview,
        "screens/agents/overview",
        "Agents: overview and sessions of a team",
        "/agents",
        &[],
        &[],
        &[]
    ),
    // Pull requests and issues (P1-P10)
    screen!(
        "P1",
        PullRequests,
        crate::screens::pull_requests::detail,
        "screens/pull_requests/detail",
        "Pull requests: one pull request",
        "/pull-requests",
        &[],
        &[],
        &["pullRequest.copyNumber"]
    ),
    screen!(
        "P2",
        PullRequests,
        crate::screens::pull_requests::code,
        "screens/pull_requests/code",
        "Pull requests: review code",
        "/pull-requests",
        &[],
        &[],
        &[]
    ),
    screen!(
        "P3",
        PullRequests,
        crate::screens::pull_requests::list,
        "screens/pull_requests/list",
        "Pull requests",
        "/pull-requests",
        &[],
        &[
            rail("Pull requests and issues"),
            command_palette("Pull requests")
        ],
        &[]
    ),
    screen!(
        "P4",
        PullRequests,
        crate::screens::pull_requests::timeline,
        "screens/pull_requests/timeline",
        "Pull requests: timeline",
        "/pull-requests",
        &[],
        &[],
        &[]
    ),
    screen!(
        "P5",
        PullRequests,
        crate::screens::pull_requests::actions,
        "screens/pull_requests/actions",
        "Pull requests: checks and actions",
        "/pull-requests",
        &[],
        &[],
        &[]
    ),
    screen!(
        "P6",
        PullRequests,
        crate::screens::pull_requests::comment,
        "screens/pull_requests/comment",
        "Pull requests: comments",
        "/pull-requests",
        &[],
        &[],
        &[]
    ),
    screen!(
        "P7",
        PullRequests,
        crate::screens::pull_requests::guide,
        "screens/pull_requests/guide",
        "Pull requests: guide",
        "/pull-requests",
        &[],
        &[],
        &[]
    ),
    screen!(
        "P8",
        PullRequests,
        crate::screens::pull_requests::pickers,
        "screens/pull_requests/pickers",
        "Pull requests: reviewers, labels and base",
        "/pull-requests",
        &[],
        &[],
        &[]
    ),
    screen!(
        "P9",
        PullRequests,
        crate::screens::issues::list,
        "screens/issues/list",
        "Issues",
        "/issues",
        &[],
        &[command_palette("Issues")],
        &[]
    ),
    screen!(
        "P10",
        PullRequests,
        crate::screens::issues::detail,
        "screens/issues/detail",
        "Issues: one issue",
        "/issues",
        &[],
        &[],
        &[]
    ),
    // Files and diffs (D1-D8)
    screen!(
        "D1",
        FilesDiffs,
        crate::screens::thread::panel::diff,
        "screens/thread/panel/diff",
        "Diffs: the viewer",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &["diff.toggle"]
    ),
    screen!(
        "D2",
        FilesDiffs,
        crate::screens::thread::panel::file,
        "screens/thread/panel/file",
        "Files: the text and code viewer",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "D3",
        FilesDiffs,
        crate::screens::thread::panel::files,
        "screens/thread/panel/files",
        "Files: the tree",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "D4",
        FilesDiffs,
        crate::screens::thread::panel::diff::files,
        "screens/thread/panel/diff/files",
        "Diffs: list of files and comments",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "D5",
        FilesDiffs,
        crate::screens::thread::panel::file::media,
        "screens/thread/panel/file/media",
        "Files: pictures, sound and video",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "D6",
        FilesDiffs,
        crate::screens::thread::panel::file::table,
        "screens/thread/panel/file/table",
        "Files: tables and notebooks",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "D7",
        FilesDiffs,
        crate::screens::thread::panel::file::document,
        "screens/thread/panel/file/document",
        "Files: PDF and Office",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "D8",
        FilesDiffs,
        crate::screens::search,
        "screens/search",
        "Files: search in files and the file picker",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &["filePicker.toggle", "projectSearch.toggle"]
    ),
    // Terminal, browser, voice, workflows and pairing (T1-T10)
    screen!(
        "T1",
        Tools,
        crate::screens::thread::terminal,
        "screens/thread/terminal",
        "Terminal",
        "/<environmentId>/<threadId>",
        &[],
        &[
            title_menu(MenuId::Terminal, "New Terminal"),
            title_menu(MenuId::Terminal, "Toggle Terminal"),
            title_menu(MenuId::Terminal, "Split Terminal"),
            title_menu(MenuId::Terminal, "Split Terminal Vertically")
        ],
        &[
            "terminal.toggle",
            "terminal.new",
            "terminal.split",
            "terminal.splitVertical",
            "terminal.close"
        ]
    ),
    screen!(
        "T2",
        Tools,
        crate::screens::thread::panel::browser,
        "screens/thread/panel/browser",
        "Browser panel",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[
            "preview.toggle",
            "preview.refresh",
            "preview.focusUrl",
            "preview.zoomIn",
            "preview.zoomOut",
            "preview.resetZoom",
            "preview.find"
        ]
    ),
    screen!(
        "T3",
        Tools,
        crate::screens::thread::panel::device,
        "screens/thread/panel/device",
        "Device panel",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "T4",
        Tools,
        crate::screens::thread::voice,
        "screens/thread/voice",
        "Voice input",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &["composer.dictation"]
    ),
    screen!(
        "T5",
        Tools,
        crate::screens::workflows::run,
        "screens/workflows/run",
        "Workflows: the run and its steps",
        "/workflows",
        &[],
        &[],
        &[]
    ),
    screen!(
        "T6",
        Tools,
        crate::screens::thread::mcp_view,
        "screens/thread/mcp_view",
        "Interactive views of MCP servers",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "T7",
        Tools,
        crate::screens::connect,
        "screens/connect",
        "Pairing & Connect",
        "/pair",
        &[],
        &[command_palette("Pairing & Connect")],
        &[]
    ),
    screen!(
        "T8",
        Tools,
        crate::screens::workflows::list,
        "screens/workflows/list",
        "Workflows",
        "/workflows",
        &[],
        &[],
        &[]
    ),
    screen!(
        "T9",
        Tools,
        crate::screens::thread::panel::servers,
        "screens/thread/panel/servers",
        "Chat: servers of a thread",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    screen!(
        "T10",
        Tools,
        crate::screens::thread::scripts,
        "screens/thread/scripts",
        "Project scripts",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    // Usage and smaller screens (U1-U11)
    screen!(
        "U1",
        Usage,
        crate::screens::usage,
        "screens/usage",
        "Usage",
        "/usage",
        &[],
        &[rail("Usage"), command_palette("Usage")],
        &["usage.open"]
    ),
    screen!(
        "U2",
        Usage,
        crate::screens::usage::limits,
        "screens/usage/limits",
        "Usage: limits and prices",
        "/usage",
        &[],
        &[],
        &[]
    ),
    screen!(
        "U3",
        Misc,
        crate::screens::marketplace,
        "screens/marketplace",
        "Marketplace",
        "/marketplace",
        &[],
        &[rail("Marketplace"), command_palette("Marketplace")],
        &[]
    ),
    screen!(
        "U4",
        Misc,
        crate::screens::welcome,
        "screens/welcome",
        "Welcome",
        "/welcome",
        &[],
        &[],
        &[]
    ),
    screen!(
        "U5",
        Misc,
        crate::shell::palette,
        "shell/palette",
        "Command palette",
        "*",
        &[],
        &[
            title_menu(MenuId::View, "Command Palette…"),
            title_menu(MenuId::Help, "Command Palette")
        ],
        &[
            "commandPalette.toggle",
            "filePicker.toggle",
            "projectSearch.toggle"
        ]
    ),
    screen!(
        "U6",
        Misc,
        crate::shell::notifications,
        "shell/notifications",
        "Notifications",
        "*",
        &[],
        &[],
        &[]
    ),
    screen!(
        "U7",
        Misc,
        crate::screens::add_project,
        "screens/add_project",
        "Adding a project",
        "/settings/projects",
        &[],
        &[title_menu(MenuId::File, "Add Project…")],
        &[]
    ),
    screen!(
        "U8",
        Misc,
        crate::shell::updates,
        "shell/updates",
        "Updates",
        "*",
        &[],
        &[command_palette("Updates")],
        &[]
    ),
    screen!(
        "U9",
        Misc,
        crate::screens::snooze,
        "screens/snooze",
        "Snoozing at an own time",
        "*",
        &[],
        &[],
        &[]
    ),
    screen!(
        "U10",
        Misc,
        crate::screens::worktrees,
        "screens/worktrees",
        "Worktrees: several at once and the base branch",
        "*",
        &[],
        &[command_palette("Worktrees")],
        &[]
    ),
    screen!(
        "U11",
        Misc,
        crate::screens::thread::panel::related,
        "screens/thread/panel/related",
        "Related threads and automations",
        "/<environmentId>/<threadId>",
        &[],
        &[],
        &[]
    ),
    // Shell-less utility pages
    screen!(
        "UT1",
        Utility,
        crate::screens::utility::connect,
        "screens/utility/connect",
        "Connect",
        "/connect",
        &[],
        &[],
        &[]
    ),
    screen!(
        "UT2",
        Utility,
        crate::screens::utility::connect_agent,
        "screens/utility/connect_agent",
        "Connect agent",
        "/connect-agent",
        &[],
        &[],
        &[]
    ),
    screen!(
        "UT3",
        Utility,
        crate::screens::utility::approve_agent,
        "screens/utility/approve_agent",
        "Approve agent",
        "/approve-agent",
        &[],
        &[],
        &[]
    ),
    screen!(
        "UT4",
        Utility,
        crate::screens::utility::guest,
        "screens/utility/guest",
        "Guest",
        "/guest",
        &[],
        &[],
        &[]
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
            return screen_by_id(if route.has_query_key("run") {
                "T5"
            } else {
                "T8"
            });
        }
        // The themes stand alone until the page around them is connected.
        "/settings/appearance" if !crate::screens::settings::appearance::IMPLEMENTED => {
            return screen_by_id("S7");
        }
        // So do the limits until the usage page is connected.
        "/usage" if !crate::screens::usage::IMPLEMENTED => return screen_by_id("U2"),
        _ => {}
    }
    if route.is_chat_pathname() {
        return screen_by_id("C1");
    }
    for screen in SCREENS {
        // `/<environmentId>/<threadId>` also fits `/settings/general`; chat was answered above.
        let is_chat = screen.route.starts_with("/<");
        if screen.route != "*" && !is_chat && route_matches(screen.route, pathname) {
            return Some(screen);
        }
    }
    SCREENS.iter().find(|screen| {
        screen
            .extra_routes
            .iter()
            .any(|pattern| route_matches(pattern, pathname))
    })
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
    use super::super::shortcuts::{DEFAULT_SHORTCUTS, binding_for_command};
    use super::*;
    use std::path::Path;

    fn screens_in_group(group: ScreenGroup) -> usize {
        SCREENS
            .iter()
            .filter(|screen| screen.group == group)
            .count()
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
        for id in [
            "C1", "S1", "S25", "F8", "A10", "P10", "D8", "T10", "U11", "UT1",
        ] {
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
        assert_eq!(
            screen_for_route(&Route::parse("/env/thread")).unwrap().id,
            "C1"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/draft/d1")).unwrap().id,
            "C1"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/settings")).unwrap().id,
            "F8"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/settings/general"))
                .unwrap()
                .id,
            "F8"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/settings/providers"))
                .unwrap()
                .id,
            "S1"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/settings/threads"))
                .unwrap()
                .id,
            "S10"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/settings/worktrees"))
                .unwrap()
                .id,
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
            screen_for_route(&Route::parse("/pull-requests"))
                .unwrap()
                .id,
            "P3"
        );
        assert_eq!(
            screen_for_route(&Route::parse(
                "/pull-requests?selectedUrl=https%3A%2F%2Fexample.test%2F1"
            ))
            .unwrap()
            .id,
            "P1"
        );
        assert_eq!(screen_for_route(&Route::parse("/issues")).unwrap().id, "P9");
        assert_eq!(
            screen_for_route(&Route::parse("/issues?key=acme-1"))
                .unwrap()
                .id,
            "P10"
        );
        assert_eq!(screen_for_route(&Route::parse("/usage")).unwrap().id, "U2");
        assert_eq!(
            screen_for_route(&Route::parse("/marketplace")).unwrap().id,
            "U3"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/workflows")).unwrap().id,
            "T8"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/workflows?run=r1"))
                .unwrap()
                .id,
            "T5"
        );
        assert_eq!(screen_for_route(&Route::parse("/pair")).unwrap().id, "T7");
        assert_eq!(
            screen_for_route(&Route::parse("/connect")).unwrap().id,
            "UT1"
        );
        assert_eq!(
            screen_for_route(&Route::parse("/approve-agent"))
                .unwrap()
                .id,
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
    fn folders_match_issue_where_paths() {
        for (id, slug, folder) in [
            (
                "C1",
                "screens/thread/timeline",
                "src/screens/thread/timeline",
            ),
            ("C3", "shell/sidebar", "src/shell/sidebar"),
            ("D8", "screens/search", "src/screens/search"),
            (
                "P3",
                "screens/pull_requests/list",
                "src/screens/pull_requests/list",
            ),
            ("P9", "screens/issues/list", "src/screens/issues/list"),
            ("P10", "screens/issues/detail", "src/screens/issues/detail"),
            ("S10", "screens/settings/chat", "src/screens/settings/chat"),
            ("T8", "screens/workflows/list", "src/screens/workflows/list"),
            ("U1", "screens/usage", "src/screens/usage"),
            ("U5", "shell/palette", "src/shell/palette"),
            ("U6", "shell/notifications", "src/shell/notifications"),
            ("U8", "shell/updates", "src/shell/updates"),
            ("U9", "screens/snooze", "src/screens/snooze"),
        ] {
            let screen = screen_by_id(id).unwrap();
            assert_eq!(screen.slug, slug, "{id} slug");
            assert_eq!(screen.folder(), folder, "{id} folder");
            assert!(
                !screen.slug.starts_with("misc/") && !screen.slug.contains("_threads"),
                "{id} still uses an old plan folder"
            );
        }
    }

    #[test]
    fn route_patterns_match_one_segment_parameters() {
        assert!(route_matches(
            "/agents/teams/<groupId>/settings",
            "/agents/teams/t1/settings"
        ));
        assert!(!route_matches(
            "/agents/teams/<groupId>/settings",
            "/agents/teams/t1/other"
        ));
        assert!(route_matches(
            "/<environmentId>/<threadId>",
            "/env-1/thread-2"
        ));
        assert!(!route_matches("/<environmentId>/<threadId>", "/env-1"));
        assert!(route_matches("/settings/about", "/settings/about"));
    }
}
