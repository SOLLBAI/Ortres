//! Copy for Settings → Labs and Beta, copied verbatim from `LabsSettingsPanel.tsx`.

pub const BETA: &str = "Beta";
pub const BORING_SIDEBAR: &str = "Boring sidebar (group by project)";
pub const BORING_SIDEBAR_DESCRIPTION: &str = "Group sidebar threads into project folders. Pinned threads stay on top, and Snoozed and Settled stay below the folders.";
pub const BORING_SIDEBAR_MULTILINE: &str = "Two-line folder rows";
pub const BORING_SIDEBAR_MULTILINE_DESCRIPTION: &str =
    "Show folder threads on two lines: the title, then the branch, pull request, and agent.";
pub const GUEST_LINKS: &str = "Guest links";
pub const LINKED_ENVIRONMENTS: &str = "Linked environments";
pub const WORKFLOWS: &str = "Workflows";
pub const WORKFLOWS_DESCRIPTION: &str = "Run multi-step workflows from files in the workflows folder of this server's T3 home. Open them from the command palette. While off, nothing in that folder runs; runs wait until it is on again.";
pub const SKIPPED_RUNS_DESCRIPTION: &str = "How many skipped runs each workflow keeps in its history. Older skipped runs are deleted; runs that did something are always kept.";
pub const RESET_SKIPPED_RUNS: &str = "Reset skipped runs kept to default";
pub const SKIPPED_RUNS_KEPT: &str = "Skipped runs kept";
pub const SUGGEST_NEXT_PROMPT: &str = "Suggest next prompt";
pub const PROMPT_SUGGESTIONS_DESCRIPTION: &str = "Show a predicted next message in the empty composer after a Claude or Codex turn. Tab uses it. Each is an extra cached request on your plan. Needs Codex 0.165+. Claude threads update on restart.";
pub const SIMLOCK_HOSTS: &str = "Simlock device hosts";
pub const FAST_WORKTREE: &str = "Fast worktree checkout";
pub const FAST_WORKTREE_DESCRIPTION: &str = "On a Mac, clone new worktrees from a checkout cached in the T3 home folder instead of writing every file. Uses Git’s normal checkout when it can’t. Turning it off deletes the cache.";
pub const GUEST_LINKS_DESCRIPTION: &str = "Share a thread with a guest who watches it live in a browser and sends messages you approve. Needs Ortres Connect: sign in and link this machine in Sharing & access. Turning it off stops every guest link.";
pub const LINKED_ENVIRONMENTS_DESCRIPTION: &str = "Let agents here work on your other machines, and theirs here. Turn it on for each machine, then link them in Connections. While off, nothing new starts over a link; running tasks finish.";
pub const SIMLOCK_DESCRIPTION: &str = "Let the Device panel lease simulators and emulators from your own Simlock pool, added in Devices. An alpha that may change or break. Ortres never installs Simlock.";
