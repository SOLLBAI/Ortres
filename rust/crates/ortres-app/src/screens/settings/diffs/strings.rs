//! Settings → Diffs and Worktrees copy, verbatim from the web settings panels.

pub const DIFFS: &str = "Diffs";
pub const DIFF_COLORS: &str = "Diff colors";
pub const DIFF_COLORS_DESCRIPTION: &str =
    "Choose colors for additions and deletions, including change counts.";
pub const RESET_DIFF_COLORS: &str = "Reset diff colors to default";
pub const RED_GREEN: &str = "Red & green (default)";
pub const BLUE_ORANGE: &str = "Blue & orange";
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
pub const START_FROM_REMOTE: &str = "Start from remote";
pub const PROACTIVE_PANELS: &str = "Open pull requests and changes panels proactively";
pub const PROACTIVE_PANELS_DESCRIPTION: &str = "Open linked pull requests first. Otherwise, open Changes for edits to at least 3 files or 50 lines.";
pub const RESET_PROACTIVE_PANELS: &str = "Reset proactive panels to default";
pub const LINKS_IN_APP: &str = "Open pull requests in Ortres";
pub const LINKS_IN_APP_DESCRIPTION: &str = "Clicking a pull request link opens it in Ortres. Turn off to open pull request links like any other link, on your git host.";
pub const RESET_LINKS_IN_APP: &str = "Reset open pull requests in Ortres to default";
pub const WORKTREE_LOCATION: &str = "Worktree location";
pub const WORKTREE_LOCATION_DESCRIPTION: &str = "Folder where new worktrees are created, on any drive, such as D:\\worktrees or ~/worktrees. Existing worktrees stay where they are. Leave empty to use the T3 home folder.";
pub const RESET_WORKTREE_LOCATION: &str = "Reset worktree location to default";
pub const DEFAULT: &str = "Default";
pub const SUBMODULES: &str = "Submodules";
pub const SUBMODULES_DESCRIPTION: &str =
    "How new worktrees populate git submodules. Projects and their t3.json can override it.";
pub const RESET_SUBMODULES: &str = "Reset worktree submodules to default";
pub const SUBMODULE_MODES: [(&str, &str); 3] = [
    ("recursive", "Recursive"),
    ("top-level", "Top level only"),
    ("none", "Skip"),
];
