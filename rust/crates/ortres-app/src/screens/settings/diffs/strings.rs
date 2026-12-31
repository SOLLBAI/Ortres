//! Settings → Diffs and Worktrees copy, verbatim from the web settings panels.

pub const DIFFS: &str = "Diffs";
pub const DIFF_LAYOUT_DESCRIPTION: &str =
    "Show diffs stacked or side by side. The toggle in the diff toolbar changes this too.";
pub const DIFF_LAYOUT: &str = "Diff layout";
pub const RESET_DIFF_LAYOUT: &str = "Reset diff layout to default";
pub const HIDE_WHITESPACE_DESCRIPTION: &str =
    "Set whether the diff panel ignores whitespace-only edits by default.";
pub const RESET_DIFF_WHITESPACE: &str = "Reset diff whitespace changes to default";
pub const HIDE_WHITESPACE: &str = "Hide whitespace changes by default";
pub const DEFAULT_DIFF_FILE_STATE_DESCRIPTION: &str =
    "Start with files expanded or collapsed when opening diffs or a pull request's Code tab.";
pub const RESET_DEFAULT_DIFF_FILE_STATE: &str = "Reset default diff file state to default";
pub const DEFAULT_DIFF_FILE_STATE: &str = "Default diff file state";
pub const COLLAPSED: &str = "Collapsed";
pub const EXPANDED: &str = "Expanded";
pub const PULL_REQUESTS: &str = "Pull requests";
pub const STACKED: &str = "Stacked";
pub const SPLIT: &str = "Split";
pub const CREATION: &str = "Creation";
pub const BRANCHES: &str = "Branches";
pub const START_FROM_REMOTE: &str = "Start new worktrees from remote by default";
pub const START_FROM_REMOTE_DESCRIPTION: &str = "Uses the latest commit of the base branch’s tracked remote branch, even if its name differs. Otherwise uses the same-named branch on origin. Uses your local branch if that remote branch is missing.";
pub const RESET_START_FROM_REMOTE: &str = "Reset new worktrees start from remote to default";
pub const BRANCH_NAMING_DESCRIPTION: &str =
    "Choose how new worktree branches are named from your first message.";
pub const WORKTREE_BRANCH_NAMING: &str = "Worktree branch naming";
pub const STATIC_PREFIX: &str = "Static prefix";
pub const SEMANTIC_PREFIX: &str = "Semantic prefix";
pub const CUSTOM_INSTRUCTIONS: &str = "Custom instructions";
pub const SEMANTIC_DESCRIPTION: &str = "The model chooses a prefix that describes the work, such as feat/add-search, fix/login-timeout, or refactor/auth.";
pub const RESET_BRANCH_NAMING: &str = "Reset branch naming to default";
pub const BRANCH_PREFIX: &str = "Branch prefix";
pub const BRANCH_PREFIX_DESCRIPTION: &str =
    "For example, t3 or t3/ produces t3/add-search. Leave empty for no prefix.";
pub const RESET_BRANCH_PREFIX: &str = "Reset branch prefix to default";
pub const NO_PREFIX: &str = "No prefix";
pub const BRANCH_INSTRUCTIONS: &str = "Branch naming instructions";
pub const BRANCH_INSTRUCTIONS_DESCRIPTION: &str = "Appended to the naming prompt. The model returns the complete branch name; no prefix or suffix is added.";
pub const RESET_BRANCH_INSTRUCTIONS: &str = "Reset branch naming instructions to default";
pub const BRANCH_INSTRUCTIONS_PLACEHOLDER: &str =
    "Use julius/ followed by the issue ID and a short description.";
pub const WORKTREE_LAYOUT: &str = "Worktree layout";
pub const COULD_NOT_LOAD_LAYOUT: &str = "Could not load the worktree layout commands";
pub const RETRY: &str = "Retry";
pub const CREATE_COMMAND: &str = "Create command";
pub const REMOVE_COMMAND: &str = "Remove command";
pub const OFFLINE_APPROVAL: &str = "Offline machines will not get this setting";
pub const APPROVED: &str = "Approved";
pub const NEEDS_APPROVAL: &str = "Needs approval";
pub const OFF: &str = "Off";
pub const ON: &str = "On";
pub const APPROVE: &str = "Approve";
pub const REVOKE: &str = "Revoke";
pub const CANNOT_APPROVE: &str =
    "This connection cannot approve commands. Use a client that can use the terminal.";
pub const COULD_NOT_APPROVE: &str = "Could not approve the command";
pub const COULD_NOT_REVOKE: &str = "Could not revoke the approval";
pub const ALL_ENVIRONMENTS: &str = "All environments";
pub const LOADING: &str = "Loading…";
pub const ERROR: &str = "An error occurred.";
pub const DISCONNECTED: &str = "Disconnected";
pub const NO_PERMISSION: &str = "You don't have permission to change these settings.";
