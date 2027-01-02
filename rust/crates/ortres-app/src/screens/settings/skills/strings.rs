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
pub const ADD_SERVER: &str = "Add server";
pub const EDIT_SERVER: &str = "Edit";
pub const IMPORT_SERVERS: &str = "Import from agents";
pub const NEW_SERVER_TITLE: &str = "Add MCP server";
pub const EDIT_SERVER_TITLE: &str = "Edit MCP server";
pub const SAVE: &str = "Save";
pub const NAME: &str = "Name";
pub const SCOPE: &str = "Scope";
pub const ENVIRONMENT_SCOPE: &str = "All agents";
pub const PROJECT_SCOPE: &str = "One project";
pub const PROJECT_FOLDER: &str = "Project folder";
pub const TRANSPORT: &str = "Transport";
pub const STDIO_TRANSPORT: &str = "stdio";
pub const HTTP_TRANSPORT: &str = "HTTP";
pub const COMMAND: &str = "Command";
pub const ARGUMENTS: &str = "Arguments (one per line)";
pub const ENVIRONMENT: &str = "Environment (NAME=VALUE, one per line)";
pub const URL: &str = "URL";
pub const HEADERS: &str = "Headers (Name=Value, one per line)";
pub const COULD_NOT_SAVE_MCP: &str = "Could not save MCP server";
pub const COULD_NOT_IMPORT_MCP: &str = "Could not import MCP servers";
pub const NO_MCP_TO_IMPORT: &str = "No MCP servers were found in your agents' config files.";

pub fn saved_name(name: &str) -> String {
    format!("Saved {name}")
}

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
