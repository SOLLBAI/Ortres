//! Settings → Skills (`#4186`, S22). Mirrors
//! `apps/web/src/components/settings/AgentAssetsSettings.tsx` and the rules it uses from
//! `apps/web/src/components/marketplace/marketplace.logic.ts`.
//!
//! The screen owns no transport: `SkillMutations` is the single callback boundary for every
//! server call and `handle_key` returns an `Intent` for the renderer to apply. Rendering is a
//! pure projection of `ScreenState`, so nothing repaints while idle.

pub mod strings;

#[cfg(test)]
mod tests;

use strings as s;

// Temporary private stand-ins until the F2 (`crate::theme`) and F3 (`crate::ui`) foundations
// merge. Replace these two modules with those crate-level items; no other change is needed.
pub(crate) mod theme {
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Theme {
        pub foreground: u32,
        pub muted_foreground: u32,
        pub background: u32,
        pub destructive: u32,
        pub border: u32,
        pub row_height: f32,
    }
    impl Theme {
        pub fn dark() -> Self {
            Self {
                foreground: 0xf2f2f2,
                muted_foreground: 0x9ca3af,
                background: 0x111111,
                destructive: 0xef4444,
                border: 0x333333,
                row_height: 56.0,
            }
        }
        pub fn light() -> Self {
            Self {
                foreground: 0x18181b,
                muted_foreground: 0x71717a,
                background: 0xffffff,
                destructive: 0xdc2626,
                border: 0xe4e4e7,
                row_height: 56.0,
            }
        }
    }
}
pub(crate) mod ui {
    //! Temporary private controls until `crate::ui` (F3) merges.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ButtonVariant {
        Outline,
        GhostDestructive,
    }
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Button {
        pub label: String,
        pub variant: ButtonVariant,
        pub disabled: bool,
        pub busy: bool,
    }
    #[derive(Clone, Debug, PartialEq)]
    pub struct Spinner;
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Switch {
        pub checked: bool,
        pub disabled: bool,
        pub aria_label: String,
    }
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Badge {
        pub label: String,
        pub outline: bool,
    }
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Toast {
        pub title: String,
        pub description: Option<String>,
        pub error: bool,
    }
    #[derive(Clone, Debug, PartialEq)]
    pub struct Row {
        pub height: f32,
        pub top: f32,
    }
    #[derive(Clone, Debug, PartialEq)]
    pub struct Layout {
        pub width: f32,
        pub content_width: f32,
        pub row_height: f32,
        pub truncate_path: bool,
    }
    pub fn layout_at(width: f32, row_height: f32) -> Layout {
        Layout {
            width,
            content_width: width.min(720.0),
            row_height,
            truncate_path: width < 900.0,
        }
    }
    pub fn row_height(state: &super::ScreenState, theme: &super::theme::Theme) -> f32 {
        if state.mcp_busy() || state.skill_busy() || state.importing_directory().is_some() {
            theme.row_height
        } else {
            theme.row_height
        }
    }
}
use theme::Theme;
use ui::{Badge, Button, ButtonVariant, Layout, Row, Spinner, Switch, Toast};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentAssetSkill {
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub directory: String,
    pub origin: String,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentAssetMcpServer {
    pub name: String,
    pub url: Option<String>,
    pub command: Option<String>,
    pub transport: String,
    pub path: String,
    pub origin: String,
    pub source: String,
    pub disabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AgentAssetsResult {
    pub skills: Vec<AgentAssetSkill>,
    pub mcp_servers: Vec<AgentAssetMcpServer>,
    pub library_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarketplaceInstallation {
    pub update_available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarketplaceItem {
    pub id: String,
    pub category: String,
    pub installation: Option<MarketplaceInstallation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanState {
    Scanning,
    Done(AgentAssetsResult),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    Connected { can_install: bool },
    Denied,
    Disconnected(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenState {
    pub environment_id: Option<String>,
    pub connection: Connection,
    pub scan: ScanState,
    pub marketplace: Vec<MarketplaceItem>,
    pub busy_skill: Option<String>,
    pub busy_mcp: Option<String>,
    pub importing_directory: Option<String>,
    pub focus_skill: Option<usize>,
    pub focus_mcp: Option<usize>,
    pub toast: Option<Toast>,
}

impl ScreenState {
    pub fn scanning(environment_id: Option<&str>, connection: Connection) -> Self {
        Self {
            environment_id: environment_id.map(str::to_owned),
            connection,
            scan: ScanState::Scanning,
            marketplace: Vec::new(),
            busy_skill: None,
            busy_mcp: None,
            importing_directory: None,
            focus_skill: None,
            focus_mcp: None,
            toast: None,
        }
    }
    pub fn loaded(environment_id: &str, connection: Connection, result: AgentAssetsResult) -> Self {
        let mut state = Self::scanning(Some(environment_id), connection);
        state.scan = ScanState::Done(result);
        state.focus_skill = Some(0);
        state
    }
    pub fn skill_busy(&self) -> bool {
        self.busy_skill.is_some()
    }
    pub fn mcp_busy(&self) -> bool {
        self.busy_mcp.is_some()
    }
    pub fn importing_directory(&self) -> Option<&str> {
        self.importing_directory.as_deref()
    }
    pub fn result(&self) -> Option<&AgentAssetsResult> {
        if let ScanState::Done(result) = &self.scan {
            Some(result)
        } else {
            None
        }
    }
    pub fn skills(&self) -> &[AgentAssetSkill] {
        self.result().map(|r| r.skills.as_slice()).unwrap_or(&[])
    }
    pub fn mcp_servers(&self) -> &[AgentAssetMcpServer] {
        self.result()
            .map(|r| r.mcp_servers.as_slice())
            .unwrap_or(&[])
    }
    pub fn scanning_visible(&self) -> bool {
        self.environment_id.is_some() && matches!(self.scan, ScanState::Scanning)
    }
    pub fn failed_message(&self) -> Option<&str> {
        if let ScanState::Failed(message) = &self.scan {
            Some(message)
        } else {
            None
        }
    }
    pub fn can_change(&self) -> bool {
        matches!(self.environment_id, Some(_))
            && matches!(self.connection, Connection::Connected { can_install: true })
    }
    pub fn choose_environment_visible(&self) -> bool {
        self.environment_id.is_none()
    }
    pub fn disconnected_message(&self) -> Option<&str> {
        if let Connection::Disconnected(message) = &self.connection {
            Some(message)
        } else {
            None
        }
    }
    pub fn denied_visible(&self) -> bool {
        matches!(self.connection, Connection::Denied)
    }
}

/// Which state the Skills section body shows. Order matches the web render: scanning, then
/// empty, then rows; failure is rendered below both sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListState {
    Scanning,
    Empty,
    Rows,
}

pub fn skills_list_state(state: &ScreenState) -> ListState {
    if state.scanning_visible() {
        ListState::Scanning
    } else if state.skills().is_empty() {
        ListState::Empty
    } else {
        ListState::Rows
    }
}
pub fn mcp_list_state(state: &ScreenState) -> ListState {
    if state.scanning_visible() {
        ListState::Scanning
    } else if state.mcp_servers().is_empty() {
        ListState::Empty
    } else {
        ListState::Rows
    }
}

pub fn is_library_skill(skill: &AgentAssetSkill) -> bool {
    skill.origin != "project" && skill.origin != "harness"
}
pub fn is_library_mcp(server: &AgentAssetMcpServer) -> bool {
    server.origin != "project"
}

/// `OriginBadge` in the web file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginBadge {
    pub label: String,
    pub outline: bool,
}
pub fn origin_badge(origin: &str, source: &str) -> OriginBadge {
    if origin == "project" || origin == "harness" {
        OriginBadge {
            label: source.to_owned(),
            outline: true,
        }
    } else {
        OriginBadge {
            label: s::SHARED_APP_LIBRARY.to_owned(),
            outline: false,
        }
    }
}

pub fn mcp_detail(server: &AgentAssetMcpServer) -> &str {
    server
        .url
        .as_deref()
        .or(server.command.as_deref())
        .unwrap_or(&server.transport)
}
pub fn skill_slug_visible(skill: &AgentAssetSkill) -> bool {
    skill.slug != skill.name
}

pub fn library_skill_keys(result: &AgentAssetsResult) -> Vec<String> {
    let mut keys = Vec::new();
    for skill in result.skills.iter().filter(|skill| is_library_skill(skill)) {
        keys.push(skill.slug.to_lowercase());
        keys.push(skill.name.to_lowercase());
    }
    keys
}
pub fn already_in_library(result: &AgentAssetsResult, skill: &AgentAssetSkill) -> bool {
    let slug = skill.slug.to_lowercase();
    let name = skill.name.to_lowercase();
    library_skill_keys(result)
        .iter()
        .any(|key| *key == slug || *key == name)
}
pub fn can_add_to_library(state: &ScreenState, skill: &AgentAssetSkill) -> bool {
    let Some(result) = state.result() else {
        return false;
    };
    state.can_change() && !is_library_skill(skill) && !already_in_library(result, skill)
}
pub fn skill_importing(state: &ScreenState, skill: &AgentAssetSkill) -> bool {
    state.importing_directory() == Some(skill.directory.as_str())
}
pub fn skill_row_busy(state: &ScreenState, skill: &AgentAssetSkill) -> bool {
    state.busy_skill.as_deref() == Some(skill.directory.as_str())
}
pub fn mcp_row_busy(state: &ScreenState, server: &AgentAssetMcpServer) -> bool {
    state.busy_mcp.as_deref() == Some(server.name.as_str())
}

/// `marketplaceItemSlug` from contracts: the last `/` or `:` separated segment of the item id.
pub fn marketplace_item_slug(item_id: &str) -> &str {
    item_id.rsplit(['/', ':']).next().unwrap_or(item_id)
}

/// `skillUpdateItem` from `marketplace.logic.ts`.
pub fn skill_update_item<'a>(
    items: &'a [MarketplaceItem],
    slug: &str,
) -> Option<&'a MarketplaceItem> {
    let slug = slug.to_lowercase();
    items.iter().find(|item| {
        item.category == "skill"
            && item
                .installation
                .as_ref()
                .is_some_and(|i| i.update_available)
            && marketplace_item_slug(&item.id).to_lowercase() == slug
    })
}
/// `updateItems` from `marketplace.logic.ts`.
pub fn update_items(items: &[MarketplaceItem]) -> Vec<&MarketplaceItem> {
    items
        .iter()
        .filter(|item| {
            item.installation
                .as_ref()
                .is_some_and(|i| i.update_available)
        })
        .collect()
}

/// Scan errors: a server that predates agent assets answers `Unknown request tag`; show the
/// restart instruction instead of that protocol noise, like the web file.
pub fn scan_error_message(error: &str) -> String {
    if error.contains("Unknown request tag") {
        s::RESTART_REQUIRED_MESSAGE.to_owned()
    } else if error.is_empty() {
        s::THE_SCAN_FAILED.to_owned()
    } else {
        error.to_owned()
    }
}
pub fn action_error_description(error: &str, fallback: &str) -> String {
    if error.contains("Unknown request tag") {
        s::RESTART_REQUIRED_MESSAGE.to_owned()
    } else if error.is_empty() {
        fallback.to_owned()
    } else {
        error.to_owned()
    }
}

/// Every server call goes through this trait; the screen never calls the client directly.
pub trait SkillMutations {
    fn list_agent_assets(&mut self, project_roots: &[String]);
    fn install_agent_skill(&mut self, directory: &str);
    fn update_marketplace_item(&mut self, item_id: &str);
    fn remove_agent_skill(&mut self, slug: &str);
    fn remove_agent_mcp_server(&mut self, name: &str);
    fn set_agent_mcp_server_enabled(&mut self, name: &str, enabled: bool);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mutation {
    ListAssets,
    InstallSkill { directory: String },
    UpdateSkill { directory: String, item_id: String },
    RemoveSkill { directory: String, slug: String },
    RemoveMcp { name: String },
    SetMcpEnabled { name: String, enabled: bool },
}

/// Focused keyboard handling. Returns the intent, or `None` when the key is not handled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    FocusSkill(usize),
    FocusMcp(usize),
    ActivateSkill(usize),
    ActivateMcp(usize),
    UpdateSkill(usize),
    RemoveSkill(usize),
    RemoveMcp(usize),
    ToggleMcp(usize),
}

pub fn move_focus(current: Option<usize>, len: usize, delta: isize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let next = match current {
        Some(index) => (index as isize + delta).clamp(0, len as isize - 1) as usize,
        None => {
            if delta >= 0 {
                0
            } else {
                len - 1
            }
        }
    };
    Some(next)
}

pub fn handle_key(state: &ScreenState, key: &str) -> Option<Intent> {
    match key {
        "ArrowDown" => {
            move_focus(state.focus_skill, state.skills().len(), 1).map(Intent::FocusSkill)
        }
        "ArrowUp" => {
            move_focus(state.focus_skill, state.skills().len(), -1).map(Intent::FocusSkill)
        }
        "Tab" => move_focus(state.focus_mcp, state.mcp_servers().len(), 1).map(Intent::FocusMcp),
        "Enter" => state
            .focus_skill
            .filter(|i| *i < state.skills().len())
            .map(Intent::ActivateSkill),
        "Delete" if state.can_change() => state
            .focus_skill
            .filter(|i| *i < state.skills().len())
            .map(Intent::RemoveSkill),
        _ => None,
    }
}

/// Build the mutation for a row action so permission/origin checks stay in one place.
pub fn mutation_for_skill(
    state: &ScreenState,
    index: usize,
    action: SkillAction,
) -> Option<Mutation> {
    let skill = state.skills().get(index)?;
    match action {
        SkillAction::AddToLibrary => state
            .can_change()
            .then(|| skill.directory.clone())
            .filter(|_| can_add_to_library(state, skill))
            .map(|directory| Mutation::InstallSkill { directory }),
        SkillAction::Update => {
            if !state.can_change() || !is_library_skill(skill) {
                return None;
            }
            skill_update_item(&state.marketplace, &skill.slug).map(|item| Mutation::UpdateSkill {
                directory: skill.directory.clone(),
                item_id: item.id.clone(),
            })
        }
        SkillAction::Remove => {
            (state.can_change() && is_library_skill(skill)).then(|| Mutation::RemoveSkill {
                directory: skill.directory.clone(),
                slug: skill.slug.clone(),
            })
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillAction {
    AddToLibrary,
    Update,
    Remove,
}

pub fn mutation_for_mcp(state: &ScreenState, index: usize, action: McpAction) -> Option<Mutation> {
    let server = state.mcp_servers().get(index)?;
    if !state.can_change() || !is_library_mcp(server) {
        return None;
    }
    Some(match action {
        McpAction::Remove => Mutation::RemoveMcp {
            name: server.name.clone(),
        },
        McpAction::Toggle(enabled) => Mutation::SetMcpEnabled {
            name: server.name.clone(),
            enabled,
        },
    })
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpAction {
    Remove,
    Toggle(bool),
}

/// Apply a mutation to the single callback boundary.
pub fn dispatch(state: &ScreenState, mutation: &Mutation, callbacks: &mut dyn SkillMutations) {
    match mutation {
        Mutation::ListAssets => callbacks.list_agent_assets(&[]),
        Mutation::InstallSkill { directory } => callbacks.install_agent_skill(directory),
        Mutation::UpdateSkill { item_id, .. } => callbacks.update_marketplace_item(item_id),
        Mutation::RemoveSkill { slug, .. } => callbacks.remove_agent_skill(slug),
        Mutation::RemoveMcp { name } => callbacks.remove_agent_mcp_server(name),
        Mutation::SetMcpEnabled { name, enabled } => {
            callbacks.set_agent_mcp_server_enabled(name, *enabled)
        }
    }
    let _ = state;
}

/// Only the rows intersecting the viewport are built. Rows are fixed height, like the web list.
pub fn visible_range(
    offset: usize,
    len: usize,
    viewport_height: f32,
    row_height: f32,
) -> std::ops::Range<usize> {
    if len == 0 || row_height <= 0.0 || viewport_height <= 0.0 {
        return 0..0;
    }
    let first = offset.min(len);
    let visible = (viewport_height / row_height).ceil() as usize + 1;
    let end = (first + visible).min(len);
    first..end
}

/// View projection used by the GPUI renderer and tests. Row order follows the web file.
#[derive(Clone, Debug, PartialEq)]
pub enum SectionRow {
    Scanning {
        label: &'static str,
    },
    Empty {
        title: &'static str,
        hint: &'static str,
        path: String,
    },
    Skill {
        index: usize,
        name: String,
        slug: Option<String>,
        badge: OriginBadge,
        description: Option<String>,
        directory: String,
        add_button: bool,
        importing: bool,
        update: bool,
        remove: bool,
        busy: bool,
    },
    Mcp {
        index: usize,
        name: String,
        badge: OriginBadge,
        disabled: bool,
        detail: String,
        path: String,
        toggle_label: Option<String>,
        toggle_checked: bool,
        remove: bool,
        busy: bool,
    },
}
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenView {
    pub layout: Layout,
    pub rows: Vec<Row>,
    pub elements: Vec<SectionRow>,
    pub skills_header: &'static str,
    pub mcp_header: &'static str,
    pub skills_state: ListState,
    pub mcp_state: ListState,
    pub failure: Option<String>,
    pub no_environment: bool,
    pub disconnected: Option<String>,
    pub denied: bool,
    pub toast: Option<Toast>,
}

pub fn view(
    state: &ScreenState,
    theme: &Theme,
    viewport_height: f32,
    scroll_rows: usize,
) -> ScreenView {
    let layout = ui::layout_at(900.0, theme.row_height);
    let mut elements = Vec::new();
    match skills_list_state(state) {
        ListState::Scanning => elements.push(SectionRow::Scanning {
            label: s::LOADING_SKILLS,
        }),
        ListState::Empty => elements.push(SectionRow::Empty {
            title: s::NO_SKILLS_INSTALLED,
            hint: s::SKILLS_EMPTY_HINT,
            path: state
                .result()
                .map(|r| r.library_path.clone())
                .unwrap_or_default(),
        }),
        ListState::Rows => {
            let range = visible_range(
                scroll_rows,
                state.skills().len(),
                viewport_height / 2.0,
                theme.row_height,
            );
            for index in range {
                let skill = &state.skills()[index];
                let can_change = state.can_change();
                let library = is_library_skill(skill);
                elements.push(SectionRow::Skill {
                    index,
                    name: skill.name.clone(),
                    slug: skill_slug_visible(skill).then(|| skill.slug.clone()),
                    badge: origin_badge(&skill.origin, &skill.source),
                    description: skill.description.clone(),
                    directory: skill.directory.clone(),
                    add_button: can_add_to_library(state, skill),
                    importing: skill_importing(state, skill),
                    update: can_change
                        && library
                        && skill_update_item(&state.marketplace, &skill.slug).is_some(),
                    remove: can_change && library,
                    busy: skill_row_busy(state, skill),
                });
            }
        }
    }
    let mut rows = elements
        .iter()
        .enumerate()
        .map(|(i, _)| Row {
            height: theme.row_height,
            top: i as f32 * theme.row_height,
        })
        .collect::<Vec<_>>();
    match mcp_list_state(state) {
        ListState::Scanning => elements.push(SectionRow::Scanning {
            label: s::LOADING_MCP_SERVERS,
        }),
        ListState::Empty => elements.push(SectionRow::Empty {
            title: s::NO_MCP_SERVERS_INSTALLED,
            hint: s::MCP_EMPTY_HINT,
            path: state
                .result()
                .map(|r| r.library_path.clone())
                .unwrap_or_default(),
        }),
        ListState::Rows => {
            let start = rows.len();
            let range = visible_range(
                scroll_rows,
                state.mcp_servers().len(),
                viewport_height / 2.0,
                theme.row_height,
            );
            for index in range.clone() {
                let server = &state.mcp_servers()[index];
                let can_change = state.can_change() && is_library_mcp(server);
                elements.push(SectionRow::Mcp {
                    index,
                    name: server.name.clone(),
                    badge: origin_badge(&server.origin, &server.source),
                    disabled: server.disabled,
                    detail: mcp_detail(server).to_owned(),
                    path: server.path.clone(),
                    toggle_label: can_change.then(|| {
                        if server.disabled {
                            s::enable_name(&server.name)
                        } else {
                            s::disable_name(&server.name)
                        }
                    }),
                    toggle_checked: !server.disabled,
                    remove: can_change,
                    busy: mcp_row_busy(state, server),
                });
                rows.push(Row {
                    height: theme.row_height,
                    top: (start + (index - range.start)) as f32 * theme.row_height,
                });
            }
        }
    }
    ScreenView {
        layout,
        rows,
        elements,
        skills_header: s::SKILLS_TITLE,
        mcp_header: s::MCP_TITLE,
        skills_state: skills_list_state(state),
        mcp_state: mcp_list_state(state),
        failure: state.failed_message().map(str::to_owned),
        no_environment: state.choose_environment_visible(),
        disconnected: state.disconnected_message().map(str::to_owned),
        denied: state.denied_visible(),
        toast: state.toast.clone(),
    }
}

pub fn buttons_for_skill(skill: &AgentAssetSkill, view: &ScreenView, index: usize) -> Vec<Button> {
    let mut buttons = Vec::new();
    if let Some(SectionRow::Skill {
        add_button,
        importing,
        update,
        remove,
        busy,
        ..
    }) = view
        .elements
        .iter()
        .find(|row| matches!(row, SectionRow::Skill { index: i, .. } if *i == index))
    {
        if *add_button {
            buttons.push(Button {
                label: s::ADD_TO_LIBRARY.to_owned(),
                variant: ButtonVariant::Outline,
                disabled: *importing,
                busy: *importing,
            });
        }
        if *update {
            buttons.push(Button {
                label: s::UPDATE.to_owned(),
                variant: ButtonVariant::Outline,
                disabled: *busy,
                busy: *busy,
            });
        }
        if *remove {
            buttons.push(Button {
                label: s::REMOVE.to_owned(),
                variant: ButtonVariant::GhostDestructive,
                disabled: *busy,
                busy: *busy,
            });
        }
    }
    let _ = skill;
    buttons
}

pub fn switch_for_mcp(view: &ScreenView, index: usize) -> Option<Switch> {
    view.elements.iter().find_map(|row| match row {
        SectionRow::Mcp {
            index: i,
            toggle_label: Some(label),
            toggle_checked,
            busy,
            ..
        } if *i == index => Some(Switch {
            checked: *toggle_checked,
            disabled: *busy,
            aria_label: label.clone(),
        }),
        _ => None,
    })
}

pub fn spinner_visible(busy: bool) -> Option<Spinner> {
    busy.then_some(Spinner)
}
pub fn badge_for(badge: &OriginBadge) -> Badge {
    Badge {
        label: badge.label.clone(),
        outline: badge.outline,
    }
}

/// First visible index and row offset for a scroll position, clamped to the content.
pub fn scroll_offset(scroll_rows: usize, len: usize) -> usize {
    scroll_rows.min(len)
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S22";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}
