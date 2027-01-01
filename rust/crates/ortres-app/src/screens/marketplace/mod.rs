//! Marketplace (`#4230`, U3). Mirrors `MarketplacePage.tsx`, `MarketplaceItemCard.tsx`, and
//! `marketplace.logic.ts`.
//!
//! Server calls are behind `MarketplaceMutations`; the screen projects `ScreenState` purely so
//! idle rendering never repaints. Long card lists draw only the visible window. The embedded
//! `AgentAssetsLibrary` section on Installed belongs to the separate Skills screen and is left
//! out here (its heading and description remain).

mod server;
pub mod shelves;
pub mod strings;
mod view;
pub use view::{MarketplaceView, Picture};

#[cfg(test)]
mod tests;

use shelves::Shelf;
use std::collections::{HashMap, HashSet};
use strings as s;

// Temporary private stand-ins until F2 (`crate::theme`) and F3 (`crate::ui`) merge. Replace
// these modules with those crate-level items; no other change is needed.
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
    //! Temporary private controls/loading primitives until `crate::ui` (F3) merges.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Button {
        pub label: String,
        pub aria_label: Option<String>,
        pub disabled: bool,
        pub busy: bool,
    }
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Toast {
        pub title: String,
        pub description: Option<String>,
        pub error: bool,
    }
    #[derive(Clone, Debug, PartialEq)]
    pub struct Layout {
        pub width: f32,
        pub content_width: f32,
        pub columns: usize,
        pub card_height: f32,
    }
    pub const CARD_HEIGHT: f32 = 208.0;
    pub fn layout_at(width: f32) -> Layout {
        let columns = if width >= 1280.0 {
            3
        } else if width >= 640.0 {
            2
        } else {
            1
        };
        Layout {
            width,
            content_width: width,
            columns,
            card_height: CARD_HEIGHT,
        }
    }
    pub fn visible_range(
        scroll_rows: usize,
        len: usize,
        viewport_height: f32,
        row_height: f32,
    ) -> std::ops::Range<usize> {
        if len == 0 || row_height <= 0.0 || viewport_height <= 0.0 {
            return 0..0;
        }
        let first = scroll_rows.min(len);
        let visible = (viewport_height / row_height).ceil() as usize + 1;
        first..(first + visible).min(len)
    }
}
use theme::Theme;
use ui::{Button, Layout, Toast};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Discover,
    Integration,
    Mcp,
    Skill,
    AgentTemplate,
    Installed,
    Updates,
}
impl Section {
    pub const ALL: [Self; 7] = [
        Self::Discover,
        Self::Integration,
        Self::Mcp,
        Self::Skill,
        Self::AgentTemplate,
        Self::Installed,
        Self::Updates,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Discover => s::DISCOVER,
            Self::Integration => s::INTEGRATIONS,
            Self::Mcp => s::MCP_SERVERS,
            Self::Skill => s::SKILLS,
            Self::AgentTemplate => s::AGENT_TEMPLATES,
            Self::Installed => s::INSTALLED,
            Self::Updates => s::UPDATES,
        }
    }
    pub fn description(self) -> &'static str {
        match self {
            Self::Discover => s::DISCOVER_DESC,
            Self::Integration => s::INTEGRATION_DESC,
            Self::Mcp => s::MCP_DESC,
            Self::Skill => s::SKILL_DESC,
            Self::AgentTemplate => s::AGENT_TEMPLATE_DESC,
            Self::Installed => s::INSTALLED_DESC,
            Self::Updates => s::UPDATES_DESC,
        }
    }
    pub fn category(self) -> Option<Category> {
        match self {
            Self::Discover | Self::Installed | Self::Updates => None,
            other => Some(Category::from_section(other)),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Integration,
    Mcp,
    Skill,
    AgentTemplate,
}
impl Category {
    pub fn value(self) -> &'static str {
        match self {
            Self::Integration => "integration",
            Self::Mcp => "mcp",
            Self::Skill => "skill",
            Self::AgentTemplate => "agent-template",
        }
    }
    fn from_section(section: Section) -> Self {
        match section {
            Section::Integration => Self::Integration,
            Section::Mcp => Self::Mcp,
            Section::Skill => Self::Skill,
            _ => Self::AgentTemplate,
        }
    }
    pub fn from_value(value: &str) -> Option<Self> {
        match value {
            "integration" => Some(Self::Integration),
            "mcp" => Some(Self::Mcp),
            "skill" => Some(Self::Skill),
            "agent-template" => Some(Self::AgentTemplate),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Integration => s::INTEGRATIONS,
            Self::Mcp => s::MCP_SERVERS,
            Self::Skill => s::SKILLS,
            Self::AgentTemplate => s::AGENT_TEMPLATES,
        }
    }
    pub fn description(self) -> &'static str {
        match self {
            Self::Integration => s::INTEGRATION_DESC,
            Self::Mcp => s::MCP_DESC,
            Self::Skill => s::SKILL_DESC,
            Self::AgentTemplate => s::AGENT_TEMPLATE_DESC,
        }
    }
}
pub fn category_of(section: Section) -> Option<Category> {
    section.category()
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    Recommended,
    Recent,
    Name,
    Publisher,
}
impl Sort {
    pub fn value(self) -> &'static str {
        match self {
            Self::Recommended => "recommended",
            Self::Recent => "recent",
            Self::Name => "name",
            Self::Publisher => "publisher",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Recommended => s::RECOMMENDED,
            Self::Recent => s::RECENTLY_UPDATED,
            Self::Name => s::NAME,
            Self::Publisher => s::PUBLISHER,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InstallScope {
    Global,
    Project,
    Agent,
}
impl InstallScope {
    pub fn value(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Agent => "agent",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Global => s::GLOBAL,
            Self::Project => s::PROJECT,
            Self::Agent => s::AGENT_SPECIFIC,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Health {
    Connected,
    NeedsSetup,
    Error,
    Disabled,
    Ready,
    Unknown,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledTool {
    pub name: String,
    pub description: Option<String>,
    pub enabled: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    pub enabled: bool,
    pub health: Health,
    pub scope: InstallScope,
    pub project_ids: Vec<String>,
    pub agent_ids: Vec<String>,
    pub configured_credential_keys: Vec<String>,
    pub update_available: bool,
    pub installed_at: String,
    pub updated_at: String,
    pub version: Option<String>,
    pub account_label: Option<String>,
    pub health_message: Option<String>,
    pub tools: Vec<InstalledTool>,
}
impl Installation {
    pub fn update_available(&self) -> bool {
        self.update_available
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compatibility {
    pub platforms: Vec<String>,
    pub harnesses: Vec<String>,
    pub notes: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Permission {
    pub label: String,
    pub sensitive: bool,
    pub description: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialField {
    pub key: String,
    pub label: String,
    pub description: Option<String>,
    pub required: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntegrationInfo {
    pub auth_methods: Vec<String>,
    pub capabilities: Vec<String>,
    pub docs_url: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpTool {
    pub name: String,
    pub description: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpInfo {
    pub transport: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub required_env: Vec<CredentialField>,
    pub tools: Vec<McpTool>,
    pub install_instructions: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillFile {
    pub path: String,
    pub contents: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillInfo {
    pub format: String,
    pub environments: Vec<String>,
    pub dependencies: Vec<String>,
    pub files: Vec<SkillFile>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTemplateInfo {
    pub role: String,
    pub recommended_tools: Vec<String>,
    pub recommended_model: Option<String>,
    pub recommended_harness: Option<String>,
    pub execution_behavior: String,
    pub recommended_skill_ids: Vec<String>,
    pub suggested_mcp_server_ids: Vec<String>,
    pub instructions: String,
}
/// What the daily file says about an item.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemStats {
    pub stars: Option<u64>,
    /// In the last seven days.
    pub new_stars: Option<u64>,
    /// `YYYY-MM-DD`
    pub added_at: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarketplaceItem {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub description: String,
    pub publisher: String,
    pub version: Option<String>,
    pub updated_at: Option<String>,
    pub icon: String,
    pub accent: String,
    pub category: Category,
    pub tags: Vec<String>,
    pub capabilities: Vec<String>,
    pub compatibility: Compatibility,
    pub permissions: Vec<Permission>,
    pub source_url: Option<String>,
    pub repository_url: Option<String>,
    pub integration: Option<IntegrationInfo>,
    pub mcp: Option<McpInfo>,
    pub skill: Option<SkillInfo>,
    pub agent_template: Option<AgentTemplateInfo>,
    pub installation: Option<Installation>,
    pub credential_fields: Vec<CredentialField>,
    pub stats: Option<ItemStats>,
}
impl MarketplaceItem {
    pub fn installed(&self) -> bool {
        self.installation.is_some()
    }
}

// ---- marketplace.logic.ts ----
pub fn installed_items(items: &[MarketplaceItem]) -> Vec<&MarketplaceItem> {
    items
        .iter()
        .filter(|item| item.installation.is_some())
        .collect()
}
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct AssignmentScope {
    pub project_id: Option<String>,
    pub agent_id: Option<String>,
}
fn installation_applies_to(installation: &Installation, scope: &AssignmentScope) -> bool {
    if !installation.enabled {
        return false;
    }
    match installation.scope {
        InstallScope::Global => true,
        InstallScope::Project => scope
            .project_id
            .as_ref()
            .is_some_and(|project_id| installation.project_ids.contains(project_id)),
        InstallScope::Agent => scope
            .agent_id
            .as_ref()
            .is_some_and(|agent_id| installation.agent_ids.contains(agent_id)),
    }
}
pub fn installed_marketplace_items<'a>(
    items: &'a [MarketplaceItem],
    category: Category,
    scope: &AssignmentScope,
) -> Vec<&'a MarketplaceItem> {
    items
        .iter()
        .filter(|item| {
            item.category == category
                && item
                    .installation
                    .as_ref()
                    .is_some_and(|installation| installation_applies_to(installation, scope))
        })
        .collect()
}
pub fn marketplace_scope_applies(item: &MarketplaceItem) -> bool {
    item.category != Category::Integration
}
pub fn marketplace_scope_enforced(category: Category) -> bool {
    category != Category::Integration
}
pub fn effective_marketplace_scope(category: Category, scope: InstallScope) -> InstallScope {
    if marketplace_scope_enforced(category) {
        scope
    } else {
        InstallScope::Global
    }
}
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
pub fn marketplace_item_slug(item_id: &str) -> &str {
    item_id.rsplit(['/', ':']).next().unwrap_or(item_id)
}
pub fn skill_update_item<'a>(
    items: &'a [MarketplaceItem],
    slug: &str,
) -> Option<&'a MarketplaceItem> {
    let slug = slug.to_lowercase();
    items.iter().find(|item| {
        item.category == Category::Skill
            && item
                .installation
                .as_ref()
                .is_some_and(|i| i.update_available)
            && marketplace_item_slug(&item.id).to_lowercase() == slug
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarketplaceInstallDialogState {
    pub item_id: String,
    pub scope: InstallScope,
    pub project_ids: Vec<String>,
    pub agent_ids: Vec<String>,
    pub credentials: HashMap<String, String>,
    pub cleared_credential_keys: HashSet<String>,
    pub error: Option<String>,
    pub submitting: bool,
}
pub fn create_install_dialog(item: &MarketplaceItem) -> MarketplaceInstallDialogState {
    let scope = effective_marketplace_scope(
        item.category,
        item.installation
            .as_ref()
            .map(|i| i.scope)
            .unwrap_or(InstallScope::Global),
    );
    let scoped = scope != InstallScope::Global;
    MarketplaceInstallDialogState {
        item_id: item.id.clone(),
        scope,
        project_ids: if scoped {
            item.installation
                .as_ref()
                .map(|i| i.project_ids.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        },
        agent_ids: if scoped {
            item.installation
                .as_ref()
                .map(|i| i.agent_ids.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        },
        credentials: HashMap::new(),
        cleared_credential_keys: HashSet::new(),
        error: None,
        submitting: false,
    }
}
pub fn set_install_dialog_busy(
    current: Option<MarketplaceInstallDialogState>,
    item_id: &str,
    busy: bool,
    error: Option<String>,
) -> Option<MarketplaceInstallDialogState> {
    match current {
        Some(mut dialog) if dialog.item_id == item_id => {
            dialog.submitting = busy;
            dialog.error = error;
            Some(dialog)
        }
        other => other,
    }
}
pub fn missing_required_credentials(
    fields: &[CredentialField],
    credentials: &HashMap<String, String>,
) -> Vec<String> {
    fields
        .iter()
        .filter(|field| {
            field.required
                && credentials
                    .get(&field.key)
                    .map(|value| value.trim().is_empty())
                    .unwrap_or(true)
        })
        .map(|field| field.key.clone())
        .collect()
}
pub fn has_valid_scope_selection(
    scope: InstallScope,
    project_ids: &[String],
    agent_ids: &[String],
) -> bool {
    match scope {
        InstallScope::Project => !project_ids.is_empty(),
        InstallScope::Agent => !agent_ids.is_empty(),
        InstallScope::Global => true,
    }
}
pub fn configured_credential_keys_of(item: &MarketplaceItem) -> Vec<String> {
    item.installation
        .as_ref()
        .map(|i| i.configured_credential_keys.clone())
        .unwrap_or_default()
}
pub fn toggle_cleared_credential_key(
    current: Option<MarketplaceInstallDialogState>,
    key: &str,
) -> Option<MarketplaceInstallDialogState> {
    let mut dialog = current?;
    if !dialog.cleared_credential_keys.remove(key) {
        dialog.cleared_credential_keys.insert(key.to_owned());
    }
    Some(dialog)
}
pub fn finish_install_dialog(
    current: Option<MarketplaceInstallDialogState>,
    item_id: &str,
) -> Option<MarketplaceInstallDialogState> {
    current.filter(|dialog| dialog.item_id != item_id)
}
pub fn can_submit_install(
    current: Option<&MarketplaceInstallDialogState>,
    can_operate: bool,
    fields: &[CredentialField],
    category: Category,
) -> bool {
    let Some(dialog) = current else {
        return false;
    };
    if !can_operate
        || dialog.submitting
        || !missing_required_credentials(fields, &dialog.credentials).is_empty()
    {
        return false;
    }
    has_valid_scope_selection(
        effective_marketplace_scope(category, dialog.scope),
        &dialog.project_ids,
        &dialog.agent_ids,
    )
}
pub fn with_item_busy(current: &HashSet<String>, item_id: &str, busy: bool) -> HashSet<String> {
    let mut next = current.clone();
    if busy {
        next.insert(item_id.to_owned());
    } else {
        next.remove(item_id);
    }
    next
}

pub fn all_tags(items: &[MarketplaceItem]) -> Vec<String> {
    let mut tags: Vec<String> = items
        .iter()
        .flat_map(|item| item.tags.iter().cloned())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    tags.sort_by(|a, b| {
        a.to_lowercase()
            .cmp(&b.to_lowercase())
            .then_with(|| a.cmp(b))
    });
    tags
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilterOptions {
    pub category: Option<Category>,
    pub query: String,
    pub tag: Option<String>,
    pub sort: Option<Sort>,
    pub installed_only: bool,
    pub updates_only: bool,
}
pub fn filter_marketplace_items(
    items: &[MarketplaceItem],
    options: &FilterOptions,
) -> Vec<MarketplaceItem> {
    let query = options.query.trim().to_lowercase();
    let filtered: Vec<MarketplaceItem> = items
        .iter()
        .filter(|item| {
            if options
                .category
                .is_some_and(|category| item.category != category)
            {
                return false;
            }
            if options.installed_only && item.installation.is_none() {
                return false;
            }
            if options.updates_only
                && !item
                    .installation
                    .as_ref()
                    .is_some_and(|i| i.update_available)
            {
                return false;
            }
            if let Some(tag) = &options.tag
                && !item.tags.contains(tag)
            {
                return false;
            }
            if query.is_empty() {
                return true;
            }
            let haystack = [
                item.name.clone(),
                item.summary.clone(),
                item.description.clone(),
                item.publisher.clone(),
                item.category.value().to_owned(),
                item.tags.join("\n"),
                item.capabilities.join("\n"),
            ]
            .join("\n")
            .to_lowercase();
            haystack.contains(&query)
        })
        .cloned()
        .collect();
    match options.sort.unwrap_or(Sort::Recommended) {
        Sort::Recommended => filtered,
        Sort::Name => {
            let mut rows = filtered;
            rows.sort_by_key(|a| a.name.to_lowercase());
            rows
        }
        Sort::Publisher => {
            let mut rows = filtered;
            rows.sort_by(|a, b| {
                a.publisher
                    .to_lowercase()
                    .cmp(&b.publisher.to_lowercase())
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            rows
        }
        Sort::Recent => {
            let mut rows = filtered;
            rows.sort_by(|a, b| {
                // UTC timestamps sort as text, and one without a date sorts last.
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            rows
        }
    }
}
pub fn search_suggestions<'a>(
    items: &'a [MarketplaceItem],
    query: &str,
    limit: usize,
) -> Vec<&'a MarketplaceItem> {
    let normalized = query.trim().to_lowercase();
    if normalized.chars().count() < 2 {
        return Vec::new();
    }
    let mut scored: Vec<(usize, &MarketplaceItem)> = items
        .iter()
        .filter_map(|item| {
            let name = item.name.to_lowercase();
            let score = if name.starts_with(&normalized) {
                0
            } else if name.contains(&normalized) {
                1
            } else if item
                .tags
                .iter()
                .any(|tag| tag.to_lowercase().contains(&normalized))
            {
                2
            } else if item.summary.to_lowercase().contains(&normalized) {
                3
            } else {
                return None;
            };
            Some((score, item))
        })
        .collect();
    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, item)| item)
        .collect()
}
pub fn marketplace_reach(item: &MarketplaceItem) -> (usize, String) {
    (
        item.compatibility.harnesses.len(),
        item.compatibility.harnesses.join(", "),
    )
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarketplaceDependency {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub installed: bool,
}
pub fn agent_template_dependencies(
    item: &MarketplaceItem,
    items: &[MarketplaceItem],
) -> Vec<MarketplaceDependency> {
    let Some(template) = &item.agent_template else {
        return Vec::new();
    };
    let by_id: HashMap<&str, &MarketplaceItem> = items
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect();
    let mut rows = Vec::new();
    for id in &template.recommended_skill_ids {
        let found = by_id.get(id.as_str());
        rows.push(MarketplaceDependency {
            id: id.clone(),
            label: found.map(|f| f.name.clone()).unwrap_or_else(|| id.clone()),
            kind: "skill".into(),
            installed: found.and_then(|f| f.installation.as_ref()).is_some(),
        });
    }
    for id in &template.suggested_mcp_server_ids {
        let found = by_id.get(id.as_str());
        rows.push(MarketplaceDependency {
            id: id.clone(),
            label: found.map(|f| f.name.clone()).unwrap_or_else(|| id.clone()),
            kind: "mcp".into(),
            installed: found.and_then(|f| f.installation.as_ref()).is_some(),
        });
    }
    rows
}
pub fn missing_agent_template_dependencies(
    item: &MarketplaceItem,
    items: &[MarketplaceItem],
) -> Vec<MarketplaceDependency> {
    agent_template_dependencies(item, items)
        .into_iter()
        .filter(|dep| !dep.installed)
        .collect()
}
pub fn dependency_install_toast(results: &[(String, Option<String>)]) -> Toast {
    let failed: Vec<&(String, Option<String>)> = results
        .iter()
        .filter(|(_, error)| error.is_some())
        .collect();
    if failed.is_empty() {
        return Toast {
            title: s::DEPS_INSTALLED.into(),
            description: Some(s::DEPS_INSTALLED_DESC.into()),
            error: false,
        };
    }
    Toast {
        title: s::dependency_failed(failed.len()),
        description: Some(
            failed
                .iter()
                .map(|(label, error)| s::dependency_error(label, error.as_deref().unwrap_or("")))
                .collect::<Vec<_>>()
                .join("; "),
        ),
        error: true,
    }
}
pub fn resolve_marketplace_environment_id(
    machines: &[String],
    chosen: Option<&str>,
    project_env: Option<&str>,
    primary: Option<&str>,
) -> Option<String> {
    let connected = |id: &str| machines.iter().any(|machine| machine == id);
    for candidate in [chosen, project_env, primary] {
        if let Some(id) = candidate
            && connected(id)
        {
            return Some(id.to_owned());
        }
    }
    machines.first().cloned()
}
pub fn marketplace_project_options(
    projects: &[(String, String, String)],
    environment_id: Option<&str>,
) -> Vec<(String, String)> {
    let Some(environment_id) = environment_id else {
        return Vec::new();
    };
    projects
        .iter()
        .filter(|(_, _, env)| env == environment_id)
        .map(|(id, title, _)| (id.clone(), title.clone()))
        .collect()
}
pub fn marketplace_agent_options(
    providers: &HashMap<String, Vec<(String, Option<String>)>>,
    environment_id: Option<&str>,
) -> Vec<(String, String)> {
    let Some(environment_id) = environment_id else {
        return Vec::new();
    };
    providers
        .get(environment_id)
        .map(|list| {
            list.iter()
                .map(|(id, name)| {
                    (
                        id.clone(),
                        name.as_deref()
                            .map(str::trim)
                            .filter(|n| !n.is_empty())
                            .unwrap_or(id)
                            .to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}
pub fn status_label(installation: &Installation) -> &'static str {
    if !installation.enabled {
        return s::DISABLED;
    }
    match installation.health {
        Health::Connected => s::CONNECTED,
        Health::NeedsSetup => s::NEEDS_SETUP,
        Health::Error => s::ERROR,
        Health::Disabled => s::DISABLED,
        Health::Ready | Health::Unknown => s::INSTALLED,
    }
}
pub fn installed_scope_label(installation: &Installation) -> String {
    match installation.scope {
        InstallScope::Global => s::GLOBAL.to_owned(),
        InstallScope::Project => {
            if installation.project_ids.is_empty() {
                s::PROJECT.to_owned()
            } else {
                s::count_projects(installation.project_ids.len())
            }
        }
        InstallScope::Agent => {
            if installation.agent_ids.is_empty() {
                s::AGENT_SPECIFIC.to_owned()
            } else {
                s::count_agents(installation.agent_ids.len())
            }
        }
    }
}

// ---- Screen state and mutations ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    Connected { can_operate: bool },
    Denied,
    Disconnected(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogLoad {
    Loading,
    Ready,
    Failed(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    pub id: String,
    pub label: String,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenState {
    pub connection: Connection,
    pub catalog: CatalogLoad,
    pub items: Vec<MarketplaceItem>,
    pub machines: Vec<Machine>,
    pub chosen_environment: Option<String>,
    pub project_environment: Option<String>,
    pub primary_environment: Option<String>,
    pub projects: Vec<(String, String, String)>,
    pub providers: HashMap<String, Vec<(String, Option<String>)>>,
    pub section: Section,
    /// The shelf of Discover whose whole list is open.
    pub shelf: Option<Shelf>,
    /// What New counts back from.
    pub now_ms: i64,
    pub query: String,
    pub sort: Sort,
    pub tag: Option<String>,
    pub selected_id: Option<String>,
    pub install_dialog: Option<MarketplaceInstallDialogState>,
    pub install_target_id: Option<String>,
    pub pending_uninstall: Option<String>,
    pub busy_ids: HashSet<String>,
    pub toast: Option<Toast>,
    pub focus_card: usize,
    pub focus_control: usize,
    pub suggestions_open: bool,
}
impl ScreenState {
    pub fn loading() -> Self {
        Self {
            connection: Connection::Connected { can_operate: true },
            catalog: CatalogLoad::Loading,
            items: Vec::new(),
            machines: Vec::new(),
            chosen_environment: None,
            project_environment: None,
            primary_environment: None,
            projects: Vec::new(),
            providers: HashMap::new(),
            section: Section::Discover,
            shelf: None,
            now_ms: 0,
            query: String::new(),
            sort: Sort::Recommended,
            tag: None,
            selected_id: None,
            install_dialog: None,
            install_target_id: None,
            pending_uninstall: None,
            busy_ids: HashSet::new(),
            toast: None,
            focus_card: 0,
            focus_control: 0,
            suggestions_open: false,
        }
    }
    pub fn ready(items: Vec<MarketplaceItem>, machines: Vec<Machine>) -> Self {
        let mut state = Self::loading();
        state.catalog = CatalogLoad::Ready;
        state.items = items;
        state.machines = machines;
        state.chosen_environment = resolve_marketplace_environment_id(
            &state
                .machines
                .iter()
                .map(|m| m.id.clone())
                .collect::<Vec<_>>(),
            None,
            None,
            None,
        );
        state
    }
    pub fn environment_id(&self) -> Option<String> {
        resolve_marketplace_environment_id(
            &self
                .machines
                .iter()
                .map(|m| m.id.clone())
                .collect::<Vec<_>>(),
            self.chosen_environment.as_deref(),
            self.project_environment.as_deref(),
            self.primary_environment.as_deref(),
        )
    }
    pub fn can_operate(&self) -> bool {
        matches!(self.connection, Connection::Connected { can_operate: true })
    }
    pub fn failed_message(&self) -> Option<&str> {
        if let CatalogLoad::Failed(message) = &self.catalog {
            Some(message)
        } else {
            None
        }
    }
    pub fn loading_visible(&self) -> bool {
        matches!(self.catalog, CatalogLoad::Loading)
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
    pub fn selected_item(&self) -> Option<&MarketplaceItem> {
        self.selected_id
            .as_ref()
            .and_then(|id| self.items.iter().find(|item| &item.id == id))
    }
    pub fn install_target(&self) -> Option<&MarketplaceItem> {
        self.install_target_id
            .as_ref()
            .and_then(|id| self.items.iter().find(|item| &item.id == id))
    }
    pub fn section_count(&self, section: Section) -> usize {
        match section {
            Section::Discover => self
                .items
                .iter()
                .filter(|item| {
                    item.installation.is_none()
                        || item
                            .installation
                            .as_ref()
                            .is_some_and(|i| i.update_available)
                })
                .count(),
            Section::Installed => installed_items(&self.items).len(),
            Section::Updates => update_items(&self.items).len(),
            other => self
                .items
                .iter()
                .filter(|item| Some(item.category) == other.category())
                .count(),
        }
    }
    /// The shelves above the full list: only on Discover, and not while it is searched.
    pub fn shelves(&self) -> Vec<(Shelf, Vec<MarketplaceItem>)> {
        let browsing = self.section == Section::Discover
            && self.shelf.is_none()
            && self.tag.is_none()
            && self.query.trim().is_empty();
        if browsing {
            shelves::shelves(&self.items, self.now_ms)
        } else {
            Vec::new()
        }
    }
    pub fn visible_items(&self) -> Vec<MarketplaceItem> {
        if let Some(shelf) = self.shelf {
            return shelf.list(&self.items, self.now_ms);
        }
        let category = category_of(self.section);
        let options = FilterOptions {
            category: if self.section == Section::Discover {
                None
            } else {
                category
            },
            query: self.query.clone(),
            tag: if self.section == Section::Installed {
                None
            } else {
                self.tag.clone()
            },
            sort: if self.section == Section::Installed {
                Some(Sort::Recommended)
            } else {
                Some(self.sort)
            },
            installed_only: self.section == Section::Installed,
            updates_only: self.section == Section::Updates,
        };
        filter_marketplace_items(&self.items, &options)
    }
    pub fn can_submit_dialog(&self) -> bool {
        let Some(target) = self.install_target() else {
            return false;
        };
        can_submit_install(
            self.install_dialog.as_ref(),
            self.can_operate(),
            &target.credential_fields,
            target.category,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mutation {
    Reload,
    SelectEnvironment(String),
    Install {
        item_id: String,
        scope: InstallScope,
        project_ids: Vec<String>,
        agent_ids: Vec<String>,
        credentials: HashMap<String, String>,
        cleared: HashSet<String>,
    },
    Configure {
        item_id: String,
        scope: InstallScope,
        project_ids: Vec<String>,
        agent_ids: Vec<String>,
        credentials: HashMap<String, String>,
        cleared: HashSet<String>,
    },
    Uninstall {
        item_id: String,
    },
    SetEnabled {
        item_id: String,
        enabled: bool,
    },
    Test {
        item_id: String,
    },
    Update {
        item_id: String,
    },
    SetToolEnabled {
        item_id: String,
        tool: String,
        enabled: bool,
    },
    InstallDependencies {
        item_id: String,
        dependency_ids: Vec<String>,
    },
}
pub trait MarketplaceMutations {
    fn reload(&mut self);
    fn select_environment(&mut self, environment_id: &str);
    fn install(&mut self, mutation: &Mutation);
    fn configure(&mut self, mutation: &Mutation);
    fn uninstall(&mut self, item_id: &str);
    fn set_enabled(&mut self, item_id: &str, enabled: bool);
    fn test(&mut self, item_id: &str);
    fn update(&mut self, item_id: &str);
    fn set_tool_enabled(&mut self, item_id: &str, tool: &str, enabled: bool);
    fn install_dependencies(&mut self, item_id: &str, dependency_ids: &[String]);
}
/// The one boundary for every server call.
pub fn dispatch(
    state: &ScreenState,
    mutation: Mutation,
    callbacks: &mut dyn MarketplaceMutations,
) -> bool {
    match &mutation {
        Mutation::Reload => {
            callbacks.reload();
        }
        Mutation::SelectEnvironment(id) => {
            callbacks.select_environment(id);
        }
        Mutation::Install { .. } => {
            if !state.can_operate() {
                return false;
            }
            callbacks.install(&mutation);
        }
        Mutation::Configure { .. } => {
            if !state.can_operate() {
                return false;
            }
            callbacks.configure(&mutation);
        }
        Mutation::Uninstall { item_id } => {
            if !state.can_operate() {
                return false;
            }
            callbacks.uninstall(item_id);
        }
        Mutation::SetEnabled { item_id, enabled } => {
            if !state.can_operate() {
                return false;
            }
            callbacks.set_enabled(item_id, *enabled);
        }
        Mutation::Test { item_id } => {
            if !state.can_operate() {
                return false;
            }
            callbacks.test(item_id);
        }
        Mutation::Update { item_id } => {
            if !state.can_operate() {
                return false;
            }
            callbacks.update(item_id);
        }
        Mutation::SetToolEnabled {
            item_id,
            tool,
            enabled,
        } => {
            if !state.can_operate() {
                return false;
            }
            callbacks.set_tool_enabled(item_id, tool, *enabled);
        }
        Mutation::InstallDependencies {
            item_id,
            dependency_ids,
        } => {
            if !state.can_operate() {
                return false;
            }
            callbacks.install_dependencies(item_id, dependency_ids);
        }
    }
    true
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiAction {
    SetSection(Section),
    OpenShelf(Shelf),
    CloseShelf,
    SetQuery(String),
    SetSort(Sort),
    SetTag(Option<String>),
    OpenItem(String),
    CloseItem,
    OpenInstall(String),
    CloseInstall,
    SetDialogScope(InstallScope),
    ToggleProject(String),
    ToggleAgent(String),
    SetCredential(String, String),
    ToggleClearedCredential(String),
    ConfirmUninstall,
    CancelUninstall,
    SubmitInstall,
    InstallMissingDependencies,
    CloseSuggestions,
}
pub fn apply_ui(
    state: &mut ScreenState,
    action: UiAction,
    callbacks: &mut dyn MarketplaceMutations,
) {
    match action {
        UiAction::SetSection(section) => {
            state.section = section;
            state.shelf = None;
            state.focus_card = 0;
            state.tag = None;
            state.selected_id = None;
        }
        UiAction::OpenShelf(shelf) => {
            state.shelf = Some(shelf);
            state.focus_card = 0;
        }
        UiAction::CloseShelf => {
            state.shelf = None;
            state.focus_card = 0;
        }
        UiAction::SetQuery(query) => {
            state.shelf = None;
            state.query = query;
            state.suggestions_open = state.query.trim().chars().count() >= 2;
            state.focus_card = 0;
        }
        UiAction::SetSort(sort) => state.sort = sort,
        UiAction::SetTag(tag) => {
            state.shelf = None;
            state.tag = tag;
            state.section = if state.section == Section::Installed {
                Section::Discover
            } else {
                state.section
            };
            state.focus_card = 0;
        }
        UiAction::OpenItem(id) => {
            if state.can_operate() || state.items.iter().any(|i| i.id == id) {
                state.selected_id = Some(id);
            }
        }
        UiAction::CloseItem => state.selected_id = None,
        UiAction::OpenInstall(id) => {
            if state.can_operate()
                && let Some(item) = state.items.iter().find(|item| item.id == id).cloned()
            {
                state.install_dialog = Some(create_install_dialog(&item));
                state.install_target_id = Some(id);
            }
        }
        UiAction::CloseInstall => {
            state.install_dialog = None;
            state.install_target_id = None;
        }
        UiAction::SetDialogScope(scope) => {
            if let Some(mut dialog) = state.install_dialog.take() {
                dialog.scope = scope;
                dialog.error = None;
                state.install_dialog = Some(dialog);
            }
        }
        UiAction::ToggleProject(id) => {
            if let Some(mut dialog) = state.install_dialog.take() {
                if let Some(index) = dialog.project_ids.iter().position(|p| p == &id) {
                    dialog.project_ids.remove(index);
                } else {
                    dialog.project_ids.push(id);
                }
                state.install_dialog = Some(dialog);
            }
        }
        UiAction::ToggleAgent(id) => {
            if let Some(mut dialog) = state.install_dialog.take() {
                if let Some(index) = dialog.agent_ids.iter().position(|a| a == &id) {
                    dialog.agent_ids.remove(index);
                } else {
                    dialog.agent_ids.push(id);
                }
                state.install_dialog = Some(dialog);
            }
        }
        UiAction::SetCredential(key, value) => {
            if let Some(mut dialog) = state.install_dialog.take() {
                dialog.credentials.insert(key, value);
                state.install_dialog = Some(dialog);
            }
        }
        UiAction::ToggleClearedCredential(key) => {
            state.install_dialog = toggle_cleared_credential_key(state.install_dialog.take(), &key);
        }
        UiAction::ConfirmUninstall => {
            if let Some(id) = state.pending_uninstall.take() {
                let _ = dispatch(state, Mutation::Uninstall { item_id: id }, callbacks);
            }
        }
        UiAction::CancelUninstall => state.pending_uninstall = None,
        UiAction::SubmitInstall => submit_install(state, callbacks),
        UiAction::InstallMissingDependencies => {
            if let Some(item) = state.selected_item().cloned() {
                let missing = missing_agent_template_dependencies(&item, &state.items);
                if !missing.is_empty() {
                    let ids: Vec<String> = missing.iter().map(|d| d.id.clone()).collect();
                    let _ = dispatch(
                        state,
                        Mutation::InstallDependencies {
                            item_id: item.id.clone(),
                            dependency_ids: ids,
                        },
                        callbacks,
                    );
                }
            }
        }
        UiAction::CloseSuggestions => state.suggestions_open = false,
    }
}
pub fn submit_install(state: &mut ScreenState, callbacks: &mut dyn MarketplaceMutations) {
    let Some(target) = state.install_target().cloned() else {
        return;
    };
    let Some(dialog) = state.install_dialog.clone() else {
        return;
    };
    let missing = missing_required_credentials(&target.credential_fields, &dialog.credentials);
    if !missing.is_empty() {
        if let Some(mut d) = state.install_dialog.take() {
            d.error = Some(s::FILL_CREDENTIALS.into());
            state.install_dialog = Some(d);
        }
        return;
    }
    let scope = effective_marketplace_scope(target.category, dialog.scope);
    if !has_valid_scope_selection(scope, &dialog.project_ids, &dialog.agent_ids) {
        if let Some(mut d) = state.install_dialog.take() {
            d.error = Some(s::select_scope(
                &(if scope == InstallScope::Agent {
                    "agent"
                } else {
                    "project"
                })
                .to_lowercase(),
            ));
            state.install_dialog = Some(d);
        }
        return;
    }
    if !can_submit_install(
        Some(&dialog),
        state.can_operate(),
        &target.credential_fields,
        target.category,
    ) {
        return;
    }
    let mutation = if target.installation.is_none() {
        Mutation::Install {
            item_id: target.id.clone(),
            scope,
            project_ids: dialog.project_ids.clone(),
            agent_ids: dialog.agent_ids.clone(),
            credentials: dialog.credentials.clone(),
            cleared: dialog.cleared_credential_keys.clone(),
        }
    } else {
        Mutation::Configure {
            item_id: target.id.clone(),
            scope,
            project_ids: dialog.project_ids.clone(),
            agent_ids: dialog.agent_ids.clone(),
            credentials: dialog.credentials.clone(),
            cleared: dialog.cleared_credential_keys.clone(),
        }
    };
    if let Some(mut d) = state.install_dialog.take() {
        d.error = None;
        d.submitting = true;
        state.install_dialog = Some(d);
    }
    let _ = dispatch(state, mutation, callbacks);
}
pub fn open_uninstall(state: &mut ScreenState, item_id: &str) {
    if state.can_operate()
        && state
            .items
            .iter()
            .any(|item| item.id == item_id && item.installation.is_some())
    {
        state.pending_uninstall = Some(item_id.to_owned());
    }
}
pub fn uninstall_prompt(item: &MarketplaceItem) -> String {
    s::uninstall_confirm(&item.name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OperationResult {
    Saved {
        machine: Option<String>,
    },
    Enabled(bool),
    Tested {
        ok: bool,
        message: Option<String>,
    },
    Updated,
    Uninstalled,
    ToolChanged,
    DependencyResults(Vec<(String, Option<String>)>),
    Failed {
        title: String,
        detail: Option<String>,
    },
}
/// Applies a finished server operation to the screen state and toast.
pub fn apply_result(state: &mut ScreenState, item_id: &str, result: OperationResult) {
    let item = state.items.iter().find(|item| item.id == item_id).cloned();
    match result {
        OperationResult::Saved { machine } => {
            if let Some(mut dialog) = state.install_dialog.take() {
                if dialog.item_id == item_id {
                    dialog.submitting = false;
                    state.install_dialog = None;
                    state.install_target_id = None;
                } else {
                    state.install_dialog = Some(dialog);
                }
            }
            if let Some(item) = &item {
                if item.installation.is_none() {
                    state.toast = Some(Toast {
                        title: s::INSTALLED_TOAST.into(),
                        description: Some(s::available_on(&item.name, machine.as_deref())),
                        error: false,
                    });
                } else {
                    state.toast = Some(Toast {
                        title: s::RESOURCE_UPDATED.into(),
                        description: Some(match &machine {
                            Some(machine) => s::saved_on(machine),
                            None => s::ASSIGNMENT_SAVED.into(),
                        }),
                        error: false,
                    });
                }
            }
        }
        OperationResult::Enabled(enabled) => {
            state.toast = Some(Toast {
                title: if enabled { s::ENABLED } else { s::DISABLED }.into(),
                description: item.map(|i| i.name),
                error: false,
            })
        }
        OperationResult::Tested { ok, message } => {
            state.toast = Some(Toast {
                title: if ok {
                    s::CONNECTION_TEST
                } else {
                    s::CONNECTION_TEST_FAILED
                }
                .into(),
                description: Some(message.unwrap_or_else(|| s::COMPLETED.into())),
                error: !ok,
            })
        }
        OperationResult::Updated => {
            state.toast = Some(Toast {
                title: s::UPDATED.into(),
                description: item.map(|i| i.name),
                error: false,
            })
        }
        OperationResult::Uninstalled => {
            state.toast = Some(Toast {
                title: s::UNINSTALLED.into(),
                description: item.map(|i| i.name),
                error: false,
            })
        }
        OperationResult::ToolChanged => state.toast = None,
        OperationResult::DependencyResults(results) => {
            state.toast = Some(dependency_install_toast(&results))
        }
        OperationResult::Failed { title, detail } => {
            state.toast = Some(Toast {
                title,
                description: Some(detail.unwrap_or_else(|| s::OPERATION_INCOMPLETE.into())),
                error: true,
            })
        }
    }
}

// ---- View models ----

#[derive(Clone, Debug, PartialEq)]
pub struct SectionTab {
    pub section: Section,
    pub label: &'static str,
    pub count: usize,
    pub active: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct CardModel {
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub version: Option<String>,
    pub badge: String,
    pub summary: String,
    pub capabilities: Vec<String>,
    pub reach_count: usize,
    pub reach_label: String,
    pub installed: bool,
    pub busy: bool,
    pub manage: Button,
    pub uninstall: Option<Button>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct SuggestionModel {
    pub id: String,
    pub name: String,
    pub category_label: &'static str,
}
#[derive(Clone, Debug, PartialEq)]
pub struct DetailSection {
    pub title: &'static str,
    pub lines: Vec<String>,
    pub items: Vec<(String, bool)>,
    pub code: Option<String>,
    pub instructions: Option<String>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct DetailModel {
    pub item_id: String,
    pub name: String,
    pub meta: String,
    pub category_label: &'static str,
    pub description: String,
    pub capabilities: Vec<String>,
    pub compatibility: String,
    pub compatibility_notes: Option<String>,
    pub permissions: Vec<(String, String, bool)>,
    pub details: Vec<DetailSection>,
    pub dependencies: Vec<(String, bool)>,
    pub install_missing_deps: Option<Button>,
    pub installation: Option<Vec<String>>,
    pub tools: Vec<(String, Option<String>, bool)>,
    pub tags: Vec<String>,
    pub primary: Option<Button>,
    pub configure: Option<Button>,
    pub test: Option<Button>,
    pub toggle_enabled: Option<Button>,
    pub update: Option<Button>,
    pub uninstall: Option<Button>,
    pub source: Option<String>,
    pub repository: Option<String>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct InstallDialogView {
    pub title: String,
    pub summary: String,
    pub error: Option<String>,
    pub dependencies: Vec<(String, bool)>,
    pub credential_fields: Vec<CredentialView>,
    pub scope: Option<(String, Vec<(String, bool)>, String)>,
    pub projects: Vec<(String, String, bool)>,
    pub agents: Vec<(String, String, bool)>,
    pub no_projects: bool,
    pub no_agents: bool,
    pub cancel: Button,
    pub submit: Button,
    pub show_scope: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct CredentialView {
    pub key: String,
    pub label: String,
    pub description: Option<String>,
    pub value: String,
    pub placeholder: Option<String>,
    pub saved: bool,
    pub cleared: bool,
    pub remove_label: String,
    pub keep_label: String,
}
#[derive(Clone, Debug, PartialEq)]
pub struct DialogModel {
    pub environment_select: Option<(String, Vec<(String, String)>, bool)>,
    pub machine_missing: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenView {
    pub layout: Layout,
    pub sidebar: Vec<SectionTab>,
    pub title: &'static str,
    pub description: &'static str,
    pub machine: (String, Vec<(String, String)>, String),
    pub search_placeholder: &'static str,
    pub query: String,
    pub tag: Option<(String, String)>,
    pub suggestions: Vec<SuggestionModel>,
    pub sort: (Vec<String>, String),
    pub tags: Vec<(String, bool)>,
    pub clear_tag: Option<Button>,
    pub cards: Vec<CardModel>,
    pub total_cards: usize,
    pub cards_top: f32,
    pub unavailable: Option<(String, Button)>,
    pub empty: Option<(&'static str, &'static str)>,
    pub library_section: bool,
    pub loading: bool,
    pub denied: bool,
    pub disconnected: Option<String>,
    pub detail: Option<DetailModel>,
    pub install_dialog: Option<InstallDialogView>,
    pub uninstall_prompt: Option<(String, String)>,
    pub toast: Option<Toast>,
    pub focused_card: usize,
}

fn item_meta(item: &MarketplaceItem) -> String {
    let mut meta = item.publisher.clone();
    if let Some(version) = &item.version {
        meta.push_str(&format!(" · v{version}"));
    }
    if let Some(updated) = &item.updated_at {
        meta.push_str(&format!(" · {updated}"));
    }
    meta
}
fn card_model(state: &ScreenState, item: &MarketplaceItem) -> CardModel {
    let can = state.can_operate();
    let busy = state.busy_ids.contains(&item.id);
    let installed = item.installed();
    let (count, label) = marketplace_reach(item);
    CardModel {
        id: item.id.clone(),
        name: item.name.clone(),
        publisher: item.publisher.clone(),
        version: item.version.clone(),
        badge: item
            .installation
            .as_ref()
            .map(status_label)
            .unwrap_or(item.category.label())
            .to_owned(),
        summary: item.summary.clone(),
        capabilities: item.capabilities.iter().take(2).cloned().collect(),
        reach_count: count,
        reach_label: label,
        installed,
        busy,
        manage: Button {
            label: if installed { s::MANAGE } else { s::INSTALL }.into(),
            aria_label: Some(if installed {
                s::MANAGE.into()
            } else {
                s::install_name(&item.name)
            }),
            disabled: busy || (!installed && !can),
            busy,
        },
        uninstall: (installed && can).then(|| Button {
            label: s::UNINSTALL.into(),
            aria_label: Some(s::UNINSTALL.into()),
            disabled: busy,
            busy,
        }),
    }
}
fn detail_model(state: &ScreenState, item: &MarketplaceItem, can: bool) -> DetailModel {
    let busy = state.busy_ids.contains(&item.id);
    let installation = item.installation.as_ref();
    let installed = installation.is_some();
    let mut details = Vec::new();
    if let Some(info) = &item.integration {
        details.push(DetailSection {
            title: s::INTEGRATION_DETAILS,
            lines: vec![
                s::auth_methods(&info.auth_methods.join(", ")),
                s::capabilities_list(&info.capabilities.join(", ")),
            ],
            items: Vec::new(),
            code: None,
            instructions: info.docs_url.clone(),
        });
    }
    if let Some(info) = &item.mcp {
        let command = info.command.clone().unwrap_or_else(|| s::REMOTE.into());
        let code = info.command.as_ref().map(|cmd| {
            if info.args.is_empty() {
                cmd.clone()
            } else {
                format!("{cmd} {}", info.args.join(" "))
            }
        });
        details.push(DetailSection {
            title: s::MCP_DETAILS,
            lines: vec![s::transport(&info.transport), s::command(&command)],
            items: vec![
                (
                    s::REQUIRED_ENVIRONMENT.into(),
                    info.required_env.iter().all(|f| f.required),
                ),
                (s::TOOLS.into(), info.tools.is_empty()),
            ],
            code,
            instructions: info.install_instructions.clone(),
        });
    }
    if let Some(info) = &item.skill {
        let mut lines = vec![format!(
            "{} · {}",
            s::format_value(&info.format),
            s::environments_value(&info.environments.join(", "))
        )];
        if !info.dependencies.is_empty() {
            lines.push(s::dependencies_value(&info.dependencies.join(", ")));
        }
        let file = info.files.first();
        details.push(DetailSection {
            title: s::SKILL_DETAILS,
            lines,
            items: Vec::new(),
            code: Some(
                file.map(|f| f.path.clone())
                    .unwrap_or_else(|| s::SKILL_MD.into()),
            ),
            instructions: Some(file.map(|f| f.contents.clone()).unwrap_or_default()),
        });
    }
    if let Some(info) = &item.agent_template {
        details.push(DetailSection {
            title: s::AGENT_TEMPLATE_DETAILS,
            lines: vec![
                s::role_value(&info.role),
                if info.recommended_tools.is_empty() {
                    s::recommended_tools(s::NONE)
                } else {
                    s::recommended_tools(&info.recommended_tools.join(", "))
                },
                s::recommended_model(
                    info.recommended_model
                        .as_deref()
                        .unwrap_or(s::ANY_COMPATIBLE),
                ),
                s::recommended_harness(
                    info.recommended_harness
                        .as_deref()
                        .unwrap_or(s::ANY_COMPATIBLE),
                ),
                s::execution_behavior(&info.execution_behavior),
            ],
            items: Vec::new(),
            code: None,
            instructions: Some(info.instructions.clone()),
        });
    }
    let dependencies: Vec<(String, bool)> = if item.agent_template.is_some() {
        agent_template_dependencies(item, &state.items)
            .into_iter()
            .map(|d| (d.label, d.installed))
            .collect()
    } else {
        Vec::new()
    };
    let missing = dependencies
        .iter()
        .filter(|(_, installed)| !installed)
        .count();
    let installation_lines = installation.map(|inst| {
        let mut lines = vec![
            s::installed_date(&inst.installed_at),
            status_label(inst).to_owned(),
            s::version_value(inst.version.as_deref().unwrap_or(s::UNKNOWN)),
        ];
        if marketplace_scope_enforced(item.category) {
            lines.push(s::scope_value(&installed_scope_label(inst)));
        }
        lines.push(s::updated_date(&inst.updated_at));
        if let Some(account) = &inst.account_label {
            lines.push(s::account_value(account));
        }
        if let Some(message) = &inst.health_message {
            lines.push(message.clone());
        }
        lines
    });
    let primary = if installed {
        Some(Button {
            label: s::MANAGE.into(),
            aria_label: Some(s::configure_name(&item.name)),
            disabled: !can,
            busy: false,
        })
    } else {
        Some(Button {
            label: s::INSTALL.into(),
            aria_label: Some(s::install_name(&item.name)),
            disabled: !can || busy,
            busy,
        })
    };
    DetailModel {
        item_id: item.id.clone(),
        name: item.name.clone(),
        meta: item_meta(item),
        category_label: item.category.label(),
        description: item.description.clone(),
        capabilities: item.capabilities.clone(),
        compatibility: format!(
            "{}{}",
            item.compatibility.platforms.join(", "),
            if item.compatibility.harnesses.is_empty() {
                String::new()
            } else {
                format!(" · {}", item.compatibility.harnesses.join(", "))
            }
        ),
        compatibility_notes: item.compatibility.notes.clone(),
        permissions: item
            .permissions
            .iter()
            .map(|p| (p.label.clone(), p.description.clone(), p.sensitive))
            .collect(),
        details,
        dependencies,
        install_missing_deps: (missing > 0).then(|| Button {
            label: s::INSTALL_MISSING_DEPS.into(),
            aria_label: Some(s::INSTALL_MISSING_DEPS.into()),
            disabled: !can || busy,
            busy,
        }),
        installation: installation_lines,
        tools: installation
            .map(|inst| {
                inst.tools
                    .iter()
                    .map(|tool| (tool.name.clone(), tool.description.clone(), tool.enabled))
                    .collect()
            })
            .unwrap_or_default(),
        tags: item.tags.clone(),
        primary,
        configure: installed.then(|| Button {
            label: s::CONFIGURE.into(),
            aria_label: Some(s::configure_name(&item.name)),
            disabled: !can || busy,
            busy,
        }),
        test: installed.then(|| Button {
            label: s::TEST.into(),
            aria_label: Some(s::TEST.into()),
            disabled: !can || busy,
            busy,
        }),
        toggle_enabled: installation
            .filter(|_| marketplace_scope_applies(item))
            .map(|inst| Button {
                label: if inst.enabled { s::DISABLE } else { s::ENABLE }.into(),
                aria_label: None,
                disabled: !can || busy,
                busy,
            }),
        update: installation
            .filter(|inst| inst.update_available)
            .map(|_| Button {
                label: s::UPDATE.into(),
                aria_label: Some(s::UPDATE.into()),
                disabled: !can || busy,
                busy,
            }),
        uninstall: installed.then(|| Button {
            label: s::UNINSTALL.into(),
            aria_label: Some(s::UNINSTALL.into()),
            disabled: !can || busy,
            busy,
        }),
        source: item.source_url.clone(),
        repository: item.repository_url.clone(),
    }
}
fn install_dialog_view(
    state: &ScreenState,
    item: &MarketplaceItem,
    dialog: &MarketplaceInstallDialogState,
) -> InstallDialogView {
    let installed = item.installation.is_some();
    let title = if installed {
        s::configure_name(&item.name)
    } else {
        s::install_name(&item.name)
    };
    let configured = configured_credential_keys_of(item);
    let credential_fields = item
        .credential_fields
        .iter()
        .map(|field| {
            let value = dialog
                .credentials
                .get(&field.key)
                .cloned()
                .unwrap_or_default();
            let saved = configured.contains(&field.key);
            let cleared = dialog.cleared_credential_keys.contains(&field.key);
            CredentialView {
                key: field.key.clone(),
                label: field.label.clone(),
                description: field.description.clone(),
                value,
                placeholder: (saved
                    && dialog
                        .credentials
                        .get(&field.key)
                        .map(|v| v.is_empty())
                        .unwrap_or(true))
                .then(|| s::LEAVE_BLANK.into()),
                saved,
                cleared,
                remove_label: s::remove_label(&field.label),
                keep_label: s::keep_label(&field.label),
            }
        })
        .collect();
    let environment_id = state.environment_id();
    let projects = marketplace_project_options(&state.projects, environment_id.as_deref());
    let agents = marketplace_agent_options(&state.providers, environment_id.as_deref());
    let scope = marketplace_scope_enforced(item.category).then(|| {
        (
            s::SCOPE.into(),
            InstallScope::ALL
                .iter()
                .map(|scope| (scope.label().into(), dialog.scope == *scope))
                .collect(),
            dialog.scope.label().into(),
        )
    });
    InstallDialogView {
        title,
        summary: item.summary.clone(),
        error: dialog.error.clone(),
        dependencies: agent_template_dependencies(item, &state.items)
            .into_iter()
            .map(|d| (d.label, d.installed))
            .collect(),
        credential_fields,
        scope,
        projects: projects
            .iter()
            .map(|(id, label)| (id.clone(), label.clone(), dialog.project_ids.contains(id)))
            .collect(),
        agents: agents
            .iter()
            .map(|(id, label)| (id.clone(), label.clone(), dialog.agent_ids.contains(id)))
            .collect(),
        no_projects: dialog.scope == InstallScope::Project && projects.is_empty(),
        no_agents: dialog.scope == InstallScope::Agent && agents.is_empty(),
        cancel: Button {
            label: s::CANCEL.into(),
            aria_label: Some(s::CANCEL.into()),
            disabled: dialog.submitting,
            busy: false,
        },
        submit: Button {
            label: if installed { s::SAVE } else { s::INSTALL }.into(),
            aria_label: Some(if installed {
                s::SAVE.into()
            } else {
                s::INSTALL.into()
            }),
            disabled: !state.can_submit_dialog(),
            busy: dialog.submitting,
        },
        show_scope: marketplace_scope_enforced(item.category),
    }
}
impl InstallScope {
    const ALL: [Self; 3] = [Self::Global, Self::Project, Self::Agent];
}

pub fn visible_cards(
    state: &ScreenState,
    viewport_height: f32,
    scroll_rows: usize,
) -> (Vec<CardModel>, usize, f32) {
    let filtered = state.visible_items();
    let total = filtered.len();
    if viewport_height <= 0.0 {
        return (
            filtered
                .iter()
                .map(|item| card_model(state, item))
                .collect(),
            total,
            0.0,
        );
    }
    let layout = ui::layout_at(900.0);
    let row_height = layout.card_height;
    let range = ui::visible_range(scroll_rows, total, viewport_height, row_height);
    let cards = filtered[range.clone()]
        .iter()
        .map(|item| card_model(state, item))
        .collect();
    (cards, total, range.start as f32 * row_height)
}
pub fn view(
    state: &ScreenState,
    _theme: &Theme,
    viewport_height: f32,
    scroll_rows: usize,
) -> ScreenView {
    let layout = ui::layout_at(900.0);
    let can = state.can_operate();
    let sidebar: Vec<SectionTab> = Section::ALL
        .iter()
        .map(|section| SectionTab {
            section: *section,
            label: section.label(),
            count: state.section_count(*section),
            active: state.section == *section,
        })
        .collect();
    let environment_id = state.environment_id();
    let machine_options: Vec<(String, String)> = state
        .machines
        .iter()
        .map(|m| (m.id.clone(), m.label.clone()))
        .collect();
    let (cards, total_cards, cards_top) = if state.loading_visible()
        || state.failed_message().is_some()
        || state.denied_visible()
        || state.disconnected_message().is_some()
    {
        (Vec::new(), 0, 0.0)
    } else {
        visible_cards(state, viewport_height, scroll_rows)
    };
    let active_section = state.section;
    let unavailable = state.failed_message().map(|message| {
        (
            message.to_owned(),
            Button {
                label: s::TRY_AGAIN.into(),
                aria_label: Some(s::TRY_AGAIN.into()),
                disabled: false,
                busy: false,
            },
        )
    });
    let empty = (state.failed_message().is_none()
        && !state.loading_visible()
        && !state.denied_visible()
        && state.disconnected_message().is_none()
        && total_cards == 0)
        .then_some((s::NO_RESOURCES, s::NO_RESOURCES_DESC));
    let suggestions = if state.suggestions_open {
        search_suggestions(&state.items, &state.query, 6)
            .into_iter()
            .map(|item| SuggestionModel {
                id: item.id.clone(),
                name: item.name.clone(),
                category_label: item.category.label(),
            })
            .collect()
    } else {
        Vec::new()
    };
    let dialog_target = state
        .install_target()
        .cloned()
        .zip(state.install_dialog.clone());
    ScreenView {
        layout,
        sidebar,
        title: active_section.label(),
        description: active_section.description(),
        machine: (
            s::INSTALLING_ON.into(),
            machine_options,
            environment_id
                .clone()
                .unwrap_or_else(|| s::NO_MACHINES.into()),
        ),
        search_placeholder: s::SEARCH_MARKETPLACE,
        query: state.query.clone(),
        tag: state
            .tag
            .as_ref()
            .map(|tag| (s::tag_value(tag), tag.clone())),
        suggestions,
        sort: (
            Sort::ALL.iter().map(|s| s.label().to_owned()).collect(),
            state.sort.label().to_owned(),
        ),
        tags: all_tags(&state.items)
            .into_iter()
            .take(12)
            .map(|tag| {
                let active = state.tag.as_ref() == Some(&tag);
                (tag, active)
            })
            .collect(),
        clear_tag: state.tag.as_ref().map(|_| Button {
            label: s::CLEAR.into(),
            aria_label: Some(s::CLEAR_TAG.into()),
            disabled: false,
            busy: false,
        }),
        cards,
        total_cards,
        cards_top,
        unavailable,
        empty,
        library_section: state.section == Section::Installed
            && state.failed_message().is_none()
            && !state.loading_visible()
            && !state.denied_visible()
            && state.disconnected_message().is_none(),
        loading: state.loading_visible(),
        denied: state.denied_visible(),
        disconnected: state.disconnected_message().map(str::to_owned),
        detail: state
            .selected_item()
            .map(|item| detail_model(state, item, can)),
        install_dialog: dialog_target
            .map(|(item, dialog)| install_dialog_view(state, &item, &dialog)),
        uninstall_prompt: state
            .pending_uninstall
            .as_ref()
            .and_then(|id| state.items.iter().find(|item| &item.id == id))
            .map(|item| (s::uninstall_confirm(&item.name), item.name.clone())),
        toast: state.toast.clone(),
        focused_card: state.focus_card,
    }
}
impl Sort {
    const ALL: [Self; 4] = [Self::Recommended, Self::Recent, Self::Name, Self::Publisher];
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    FocusCard(usize),
    OpenFocused,
    InstallFocused,
    Close,
    NextSection,
    PrevSection,
    Reload,
    Back,
}
pub fn handle_key(state: &ScreenState, key: &str) -> Option<Intent> {
    let count = state.visible_items().len();
    match key {
        "Escape" => Some(Intent::Close),
        "Tab" => Some(Intent::NextSection),
        "Shift+Tab" => Some(Intent::PrevSection),
        "ArrowRight" | "ArrowDown" => count
            .checked_sub(1)
            .map(|_| Intent::FocusCard((state.focus_card + 1).min(count.saturating_sub(1)))),
        "ArrowLeft" | "ArrowUp" => count
            .checked_sub(1)
            .map(|_| Intent::FocusCard(state.focus_card.saturating_sub(1))),
        "Enter" => (count > 0 && state.selected_id.is_none() && state.install_dialog.is_none())
            .then_some(Intent::OpenFocused),
        "i" => (count > 0 && state.selected_id.is_none() && state.install_dialog.is_none())
            .then_some(Intent::InstallFocused),
        "r" if state.failed_message().is_some() => Some(Intent::Reload),
        _ => None,
    }
}
pub fn activate_intent(
    state: &mut ScreenState,
    intent: Intent,
    callbacks: &mut dyn MarketplaceMutations,
) -> Option<UiAction> {
    match intent {
        Intent::FocusCard(index) => {
            state.focus_card = index;
            None
        }
        Intent::OpenFocused => {
            let item = state.visible_items().get(state.focus_card).cloned()?;
            let action = UiAction::OpenItem(item.id);
            apply_ui(state, action.clone(), callbacks);
            Some(action)
        }
        Intent::InstallFocused => {
            let item = state.visible_items().get(state.focus_card).cloned()?;
            let action = UiAction::OpenInstall(item.id);
            apply_ui(state, action.clone(), callbacks);
            Some(action)
        }
        Intent::Close => {
            let action = if state.install_dialog.is_some() {
                UiAction::CloseInstall
            } else if state.pending_uninstall.is_some() {
                UiAction::CancelUninstall
            } else {
                UiAction::CloseItem
            };
            apply_ui(state, action.clone(), callbacks);
            Some(action)
        }
        Intent::NextSection => {
            let idx = Section::ALL
                .iter()
                .position(|s| *s == state.section)
                .unwrap_or(0);
            apply_ui(
                state,
                UiAction::SetSection(Section::ALL[(idx + 1) % Section::ALL.len()]),
                callbacks,
            );
            Some(UiAction::SetSection(state.section))
        }
        Intent::PrevSection => {
            let idx = Section::ALL
                .iter()
                .position(|s| *s == state.section)
                .unwrap_or(0);
            let next = Section::ALL[(idx + Section::ALL.len() - 1) % Section::ALL.len()];
            apply_ui(state, UiAction::SetSection(next), callbacks);
            Some(UiAction::SetSection(state.section))
        }
        Intent::Reload => {
            let _ = dispatch(state, Mutation::Reload, callbacks);
            None
        }
        Intent::Back => None,
    }
}

pub const SCREEN_ID: &str = "U3";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    shell.kept_view("marketplace", window, cx, MarketplaceView::new)
}

/// A recorded page, for pictures.
pub fn recorded(
    picture: Picture,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::App,
) -> gpui_kit::Entity<MarketplaceView> {
    let data: serde_json::Value =
        serde_json::from_str(include_str!("recorded.json")).unwrap_or_default();
    gpui_kit::AppContext::new(cx, |cx| {
        MarketplaceView::recorded(&data, picture, window, cx)
    })
}
