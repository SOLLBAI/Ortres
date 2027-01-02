//! Text of the diff tab, as in `DiffPanel.tsx`.

pub const CHANGES: &str = "Changes";
pub const UNCOMMITTED: &str = "Uncommitted";
pub const LATEST_TURN: &str = "Latest turn";
pub const TURN: &str = "Turn";
pub const COMMIT: &str = "Commit {sha}";
pub const COMMITS: &str = "Commits";
pub const SCOPE: &str = "Diff scope: {scope}";
pub const BASE: &str = "Compare against";
pub const AUTOMATIC: &str = "Automatic";
pub const LOADING_COMMITS: &str = "Loading commits...";
pub const NO_COMMITS: &str = "No commits on this branch.";
pub const LATEST_COMMITS: &str = "Showing latest {count} commits";
pub const NO_REFS: &str = "No matching refs.";

pub const COMMENT_FILE_GONE: &str = "{path} is no longer in the diff.";
pub const COMMENT_LINES_GONE: &str = "The commented lines of {path} are no longer in the diff.";

pub const REFRESH: &str = "Refresh diff";
pub const EXPAND_ALL: &str = "Expand all files";
pub const COLLAPSE_ALL: &str = "Collapse all files";
pub const STACKED: &str = "Stacked diff view";
pub const SPLIT: &str = "Split diff view";
pub const WRAP: &str = "Enable line wrapping";
pub const NO_WRAP: &str = "Disable line wrapping";
pub const SHOW_WHITESPACE: &str = "Show whitespace changes";
pub const HIDE_WHITESPACE: &str = "Hide whitespace changes";
pub const HIDE_TESTS: &str = "Hide test files";
pub const SHOW_TEST: &str = "Show 1 hidden test file";
pub const SHOW_TESTS: &str = "Show {count} hidden test files";
pub const SHOW_TREE: &str = "Show file tree";
pub const HIDE_TREE: &str = "Hide file tree";

pub const NOT_CONNECTED: &str = "This environment is not connected.";
pub const NO_PERMISSION: &str = "This connection cannot read local diffs.";
pub const NO_THREAD: &str = "Select a thread to inspect turn diffs.";
pub const NO_TURNS: &str = "No completed turns yet.";
pub const NO_REPOSITORY: &str =
    "Turn diffs are unavailable because this project is not a git repository.";
pub const LOADING_TURN: &str = "Loading checkpoint diff...";
pub const LOADING_UNCOMMITTED: &str = "Loading uncommitted changes...";
pub const LOADING_COMMIT: &str = "Loading commit...";
pub const LOADING_CHANGES: &str = "Loading changes...";
pub const NO_CHANGES: &str = "No net changes in this selection.";
pub const NO_PATCH: &str = "No patch available for this selection.";
pub const TOOL_CALL: &str = "Tool call";
pub const LOADING_TOOL: &str = "Loading tool call diff...";
pub const NO_DIFF_RECORDED: &str = "The provider recorded file content without a diff.";
pub const BEFORE: &str = "Recorded content before";
pub const AFTER: &str = "Recorded content after";
pub const EMPTY_CONTENT: &str = "Empty content.";
pub const OMITTED_FILES: &str =
    "This tool call changed {recorded} files. The recorded patch omits {omitted} of them.";
pub const LOADING_PATCH: &str = "Loading diff…";
pub const RETRY_PATCH: &str = "Retry loading diff";
pub const PARTIAL_PATCH: &str = "Partial diff preview";
pub const PARTIAL_FILE: &str =
    "This file is too large to show in full. Counts include all changes.";
pub const TRUNCATED: &str = "This preview exceeds the size limit. Changes shown are incomplete.";

pub const EXPAND_FILE: &str = "Expand {path}";
pub const COLLAPSE_FILE: &str = "Collapse {path}";
pub const COPY_PATH: &str = "Copy file path";
pub const BINARY: &str = "Binary file";
pub const UNCHANGED: &str = "{count} unmodified lines";
pub const ONE_UNCHANGED: &str = "1 unmodified line";
pub const ADDED: &str = "Added";
pub const REMOVED: &str = "Removed";
pub const NO_LINES: &str = "No changed lines";

pub const COMMENT_ON_LINE: &str = "Comment on line {line}";
pub const COMMENT_PLACEHOLDER: &str = "Add a comment…";
pub const COMMENT_HINT: &str = "⌘/Ctrl Enter to send";
pub const CANCEL: &str = "Cancel";
pub const COMMENT: &str = "Comment";
pub const OPEN_COMMIT: &str = "Open commit {sha}";
pub const SHOW_REST: &str = "Show unmodified lines";
pub const FILE_CHANGED: &str =
    "This file changed since the diff was loaded. Refresh the diff to expand it.";
pub const NO_CONTENTS: &str = "Diff file contents are unavailable for this selection.";
pub const REPOSITORY: &str = "Repository: {name}";
pub const ALL_REPOSITORIES: &str = "All repositories";
pub const PROJECT_FOLDER: &str = "Project folder";
