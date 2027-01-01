//! The words of `AgentAssetsSettings.tsx`.

pub const RESTART_REQUIRED_MESSAGE: &str =
    "Restart this environment to load Skills & MCP from its disk.";
pub const SHARED_APP_LIBRARY: &str = "Shared · app library";
pub const UPDATE: &str = "Update";
pub const REMOVE: &str = "Remove";
pub const DISABLED: &str = "Disabled";
pub const LOADING_SKILLS: &str = "Loading skills…";
pub const LOADING_MCP_SERVERS: &str = "Loading MCP servers…";
pub const NO_SKILLS_INSTALLED: &str = "No skills installed";
pub const SKILLS_EMPTY_HINT: &str =
    "Skills you import live in the app library and are linked into Claude Code.";
pub const NO_MCP_SERVERS_INSTALLED: &str = "No MCP servers installed";
pub const MCP_EMPTY_HINT: &str = "Install MCP servers from the Marketplace or add them to mcp.json in the app library; they reach Claude Code, Codex, Cursor, OpenCode, Muse, and ACP agents.";
pub const ADD_TO_LIBRARY: &str = "Add to library";
pub const COULD_NOT_IMPORT_SKILL: &str = "Could not import skill";
pub const THE_IMPORT_FAILED: &str = "The import failed.";
pub const COULD_NOT_UPDATE_SKILL: &str = "Could not update skill";
pub const THE_UPDATE_FAILED: &str = "The update failed.";
pub const COULD_NOT_REMOVE_SKILL: &str = "Could not remove skill";
pub const THE_REMOVAL_FAILED: &str = "The removal failed.";
pub const COULD_NOT_REMOVE_MCP: &str = "Could not remove MCP server";
pub const COULD_NOT_UPDATE_MCP: &str = "Could not update MCP server";
pub const THE_SCAN_FAILED: &str = "The scan failed.";
pub const SKILLS_TITLE: &str = "Skills";
pub const MCP_TITLE: &str = "MCP servers";
pub const PROJECTS_TITLE: &str = "Available in your projects";
pub const CANCEL: &str = "Cancel";

pub fn remove_question(name: &str, harness: &str) -> String {
    format!("Remove {name} from {harness}?")
}

pub fn remove_note(path: &str) -> String {
    format!("This changes {path}.")
}

pub fn updated_name(name: &str) -> String {
    format!("Updated {name}")
}

pub fn removed_name(name: &str) -> String {
    format!("Removed {name}")
}

pub fn enable_name(name: &str) -> String {
    format!("Enable {name}")
}

pub fn disable_name(name: &str) -> String {
    format!("Disable {name}")
}
