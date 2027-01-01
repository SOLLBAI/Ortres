//! Verbatim copy from `MarketplacePage.tsx`, `MarketplaceItemCard.tsx`, and
//! `marketplace.logic.ts`. Tests compare every string with those sources.

pub const MARKETPLACE: &str = "Marketplace";
pub const MARKETPLACE_TAGLINE: &str = "Discover and manage capabilities for your agents";
pub const DISCOVER_DESC: &str = "Discover capabilities once, install them centrally, and selectively equip the agents that need them.";
pub const INSTALLED_DESC: &str =
    "Manage connected and installed resources, health, assignments, and updates.";
pub const UPDATES_DESC: &str = "Resources with a newer catalog version.";
pub const INTEGRATION_DESC: &str =
    "Connect an external service with a token. Ortres verifies and stores it; nothing uses it yet.";
pub const MCP_DESC: &str =
    "Install MCP servers, discover their tools, and decide which tools stay available.";
pub const SKILL_DESC: &str = "Add reusable instructions and workflows to the shared skill library used by compatible agents.";
pub const AGENT_TEMPLATE_DESC: &str =
    "Start from a focused role with recommended instructions, tools, skills, and MCP servers.";
pub const DISCOVER: &str = "Discover";
pub const INTEGRATIONS: &str = "Integrations";
pub const MCP_SERVERS: &str = "MCP Servers";
pub const SKILLS: &str = "Skills";
pub const AGENT_TEMPLATES: &str = "Agent Templates";
pub const INSTALLED: &str = "Installed";
pub const UPDATES: &str = "Updates";
pub const INSTALLING_ON: &str = "Installing on";
pub const NO_MACHINES: &str = "No machines connected";
pub const SEARCH_MARKETPLACE: &str = "Search marketplace";
pub const CLEAR_TAG: &str = "Clear tag";
pub const MARKETPLACE_UNAVAILABLE: &str = "Marketplace unavailable";
pub const TRY_AGAIN: &str = "Try again";
pub const RECOMMENDED: &str = "Recommended";
pub const RECENTLY_UPDATED: &str = "Recently updated";
pub const NAME: &str = "Name";
pub const PUBLISHER: &str = "Publisher";
pub const CLEAR: &str = "Clear";
pub const NO_RESOURCES: &str = "No resources found";
pub const NO_RESOURCES_DESC: &str = "Try a different search, category, or tag.";
pub const SKILLS_MCP_TITLE: &str = "Skills & MCP servers";
pub const SKILLS_MCP_DESC: &str = "Install once: MCP servers reach Claude Code, Codex, Cursor, OpenCode, Muse, and ACP agents, and skills reach Claude Code, Kilo, OpenCode, and Codex. Project skills and MCP servers only apply inside their project.";
pub const CAPABILITIES: &str = "Capabilities";
pub const COMPATIBILITY: &str = "Compatibility";
pub const PERMISSIONS: &str = "Permissions";
pub const SENSITIVE: &str = "Sensitive";
pub const INTEGRATION_DETAILS: &str = "Integration details";
pub const DOCUMENTATION: &str = "Documentation";
pub const MCP_DETAILS: &str = "MCP details";
pub const REMOTE: &str = "Remote";
pub const REQUIRED_ENVIRONMENT: &str = "Required environment";
pub const TOOLS: &str = "Tools";
pub const SKILL_DETAILS: &str = "Skill details";
pub const SKILL_MD: &str = "SKILL.md";
pub const AGENT_TEMPLATE_DETAILS: &str = "Agent template details";
pub const NONE: &str = "None";
pub const ANY_COMPATIBLE: &str = "Any compatible";
pub const DEPENDENCIES: &str = "Dependencies";
pub const MISSING: &str = "Missing";
pub const INSTALL_MISSING_DEPS: &str = "Install missing dependencies";
pub const INSTRUCTIONS: &str = "Instructions";
pub const INSTALLATION: &str = "Installation";
pub const UNKNOWN: &str = "Unknown";
pub const DISCOVERED_TOOLS: &str = "Discovered tools";
pub const TEST: &str = "Test";
pub const CONFIGURE: &str = "Configure";
pub const DISABLE: &str = "Disable";
pub const ENABLE: &str = "Enable";
pub const UPDATE: &str = "Update";
pub const UNINSTALL: &str = "Uninstall";
pub const SOURCE: &str = "Source";
pub const REPOSITORY: &str = "Repository";
pub const CLOSE: &str = "Close";
pub const INSTALL: &str = "Install";
pub const CONNECT: &str = "Connect";
pub const INSTALL_SKILL: &str = "Install skill";
pub const USE_TEMPLATE: &str = "Use template";
pub const CANCEL: &str = "Cancel";
pub const SAVE: &str = "Save";
pub const MANAGE: &str = "Manage";
pub const SAVED: &str = "Saved";
pub const WILL_BE_REMOVED: &str = "Will be removed";
pub const LEAVE_BLANK: &str = "Leave blank to keep the saved value";
pub const SCOPE: &str = "Scope";
pub const GLOBAL: &str = "Global";
pub const PROJECT: &str = "Project";
pub const AGENT_SPECIFIC: &str = "Agent-specific";
pub const PROJECTS: &str = "Projects";
pub const NO_PROJECTS: &str = "No projects available.";
pub const AGENTS: &str = "Agents";
pub const NO_AGENTS: &str = "No agent providers available.";
pub const COULD_NOT_LOAD: &str = "Could not load the marketplace.";
pub const ACTION_FAILED: &str = "Marketplace action failed";
pub const OPERATION_INCOMPLETE: &str = "The operation did not complete.";
pub const FILL_CREDENTIALS: &str = "Fill in the required credentials.";
pub const RESOURCE_UPDATED: &str = "Resource updated";
pub const ASSIGNMENT_SAVED: &str = "Assignment and configuration were saved.";
pub const INSTALLED_TOAST: &str = "Installed";
pub const ENABLED: &str = "Enabled";
pub const DISABLED: &str = "Disabled";
pub const COULD_NOT_CHANGE_STATUS: &str = "Could not change status";
pub const CONNECTION_TEST: &str = "Connection test";
pub const COMPLETED: &str = "Completed.";
pub const CONNECTION_TEST_FAILED: &str = "Connection test failed";
pub const UPDATED: &str = "Updated";
pub const UPDATE_FAILED: &str = "Update failed";
pub const UNINSTALLED: &str = "Uninstalled";
pub const UNINSTALL_FAILED: &str = "Uninstall failed";
pub const COULD_NOT_UPDATE_TOOL: &str = "Could not update tool";
pub const NOT_IN_CATALOG: &str = "Not in the catalog";
pub const DEPS_INSTALLED: &str = "Dependencies installed";
pub const DEPS_INSTALLED_DESC: &str = "Missing recommended resources were installed.";
pub const CONNECTED: &str = "Connected";
pub const NEEDS_SETUP: &str = "Needs setup";
pub const ERROR: &str = "Error";

pub fn tag_value(tag: &str) -> String {
    format!("Tag: {tag}")
}
pub fn count_harnesses(count: usize) -> String {
    format!(
        "{count} {}",
        if count == 1 { "harness" } else { "harnesses" }
    )
}
pub fn count_projects(count: usize) -> String {
    format!(
        "{count} {}",
        if count == 1 { "project" } else { "projects" }
    )
}
pub fn count_agents(count: usize) -> String {
    format!("{count} {}", if count == 1 { "agent" } else { "agents" })
}
pub fn install_name(name: &str) -> String {
    format!("Install {name}")
}
pub fn configure_name(name: &str) -> String {
    format!("Configure {name}")
}
pub fn uninstall_confirm(name: &str) -> String {
    format!("Uninstall \"{name}\"?")
}
pub fn saved_on(machine: &str) -> String {
    format!("Assignment and configuration were saved on {machine}.")
}
pub fn available_on(name: &str, machine: Option<&str>) -> String {
    match machine {
        Some(machine) => format!("{name} is now available on {machine}."),
        None => format!("{name} is now available."),
    }
}
pub fn select_scope(scope: &str) -> String {
    format!("Select at least one {scope}.")
}
pub fn auth_methods(methods: &str) -> String {
    format!("Authentication: {methods}")
}
pub fn capabilities_list(capabilities: &str) -> String {
    format!("Capabilities: {capabilities}")
}
pub fn transport(transport: &str) -> String {
    format!("Transport: {transport}")
}
pub fn command(command: &str) -> String {
    format!("Command: {command}")
}
pub fn format_value(format: &str) -> String {
    format!("Format: {format}")
}
pub fn environments_value(environments: &str) -> String {
    format!("Environments: {environments}")
}
pub fn dependencies_value(dependencies: &str) -> String {
    format!("Dependencies: {dependencies}")
}
pub fn role_value(role: &str) -> String {
    format!("Role: {role}")
}
pub fn recommended_tools(tools: &str) -> String {
    format!("Recommended tools: {tools}")
}
pub fn recommended_model(model: &str) -> String {
    format!("Recommended model: {model}")
}
pub fn recommended_harness(harness: &str) -> String {
    format!("Recommended harness: {harness}")
}
pub fn execution_behavior(behavior: &str) -> String {
    format!("Execution behavior: {behavior}")
}
pub fn installed_date(date: &str) -> String {
    format!("Installed {date}")
}
pub fn version_value(version: &str) -> String {
    format!("Version: {version}")
}
pub fn scope_value(scope: &str) -> String {
    format!("Scope: {scope}")
}
pub fn updated_date(date: &str) -> String {
    format!("Updated: {date}")
}
pub fn account_value(account: &str) -> String {
    format!("Account: {account}")
}
pub fn remove_label(label: &str) -> String {
    format!("Remove {label}")
}
pub fn keep_label(label: &str) -> String {
    format!("Keep {label}")
}
pub fn dependency_failed(count: usize) -> String {
    format!(
        "{count} {}",
        if count == 1 {
            "dependency was not installed"
        } else {
            "dependencies were not installed"
        }
    )
}
pub fn dependency_error(label: &str, error: &str) -> String {
    format!("{label}: {error}")
}

pub const LIBRARY_TITLE: &str = "Skills & MCP servers";
pub const LIBRARY_HINT: &str = "Install once: MCP servers reach Claude Code, Codex, Cursor, OpenCode, Muse, and ACP agents, and skills reach Claude Code, Kilo, OpenCode, and Codex. Project skills and MCP servers only apply inside their project.";

// The shelves of Discover, which the web page does not have.
pub const TRENDING: &str = "Trending";
pub const POPULAR: &str = "Popular";
pub const NEW: &str = "New";
pub const ALL: &str = "All";
pub const SEE_ALL: &str = "See all";
pub const BACK_TO_DISCOVER: &str = "Back to Discover";
pub const TRENDING_DESC: &str = "The most new GitHub stars in the last 7 days.";
pub const POPULAR_DESC: &str = "The most GitHub stars.";
pub const NEW_DESC: &str = "Added to the catalog in the last 30 days.";
pub fn stars(count: u64) -> String {
    match count {
        1 => "1 star".to_owned(),
        _ => format!("{} stars", short(count)),
    }
}
pub fn new_stars(count: u64) -> String {
    format!("+{} this week", short(count))
}
/// `41725` as `41.7k`, rounded down so a count is never overstated.
fn short(count: u64) -> String {
    match count {
        0..1_000 => count.to_string(),
        1_000..100_000 => match (count / 1_000, count % 1_000 / 100) {
            (thousands, 0) => format!("{thousands}k"),
            (thousands, tenth) => format!("{thousands}.{tenth}k"),
        },
        _ => format!("{}k", count / 1_000),
    }
}
