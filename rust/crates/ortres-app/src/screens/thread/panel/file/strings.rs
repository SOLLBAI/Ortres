//! Text of an opened file, as in `FilePreviewPanel.tsx`.

pub const RENDER_MARKDOWN: &str = "Show rendered markdown";
pub const MARKDOWN_SOURCE: &str = "Show markdown source";
pub const SHOW_TABLE: &str = "Show table";
pub const SHOW_SOURCE: &str = "Show source";
pub const WRAP: &str = "Enable word wrap";
pub const NO_WRAP: &str = "Disable word wrap";
pub const COPY: &str = "Copy contents";
pub const COPIED: &str = "Copied";
pub const SAVE: &str = "Save file";
pub const SHOW_EXPLORER: &str = "Show file explorer";
pub const HIDE_EXPLORER: &str = "Hide file explorer";
pub const CONTENTS: &str = "File contents";

pub const LOADING: &str = "Loading file…";
pub const NOT_CONNECTED: &str = "This environment is not connected.";
pub const NO_PERMISSION: &str = "This connection cannot read host files.";
pub const NO_PROJECT: &str = "Files are only available when a project is open.";
pub const READ_ONLY: &str =
    "Read-only connection. Unsaved edits are kept until write access returns.";
pub const FAILED: &str = "Unable to load file preview.";
pub const SAVE_FAILED: &str = "Could not save file";
pub const CONFLICT: &str = "The file changed on disk; your edits were kept.";
pub const KEEP_MINE: &str = "Overwrite with my edits";
pub const RETRY: &str = "Try again";

pub const NOT_A_FILE: &str = "The path is a directory or special file, not a regular file.";
pub const BINARY: &str = "The file is binary and cannot be displayed as text.";
pub const OUTSIDE: &str = "The requested path is outside the workspace.";
pub const RESOLVES_OUTSIDE: &str = "The path resolves to a location outside the workspace.";
pub const UNREADABLE: &str =
    "The file could not be accessed or read. It may be missing or inaccessible.";
pub const LINES: &str = "{count} lines · {size}";
pub const DELETE_COMMENT: &str = "Delete comment";
pub const FIND_IN_FILE: &str = "Find in file";
pub const PREVIOUS_MATCH: &str = "Previous match";
pub const NEXT_MATCH: &str = "Next match";
