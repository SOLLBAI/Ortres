//! Text of the thread's header, branch bar and Git actions, word for word from the web app.

pub const BUSY: &str = "Git action in progress.";
pub const NO_STATUS: &str = "Git status is unavailable.";
pub const COMMIT: &str = "Commit";
pub const PUSH: &str = "Push";
pub const PULL: &str = "Pull";
pub const SYNC: &str = "Sync ref";
pub const PUBLISH: &str = "Publish repository";
pub const COMMIT_PUSH: &str = "Commit & push";
pub const COMMIT_PUSH_REQUEST: &str = "Commit, push & {short}";
pub const PUSH_AND_CREATE: &str = "Push & create {short}";
pub const CREATE_REQUEST: &str = "Create {short}";
pub const CLEAN: &str = "Worktree is clean. Make changes before committing.";
pub const PUSH_DETACHED: &str = "Detached HEAD: check out a branch before pushing.";
pub const PUSH_BEHIND: &str = "Branch is behind upstream. Pull/rebase before pushing.";
pub const PUSH_NO_ORIGIN: &str = "Add an \"origin\" remote before pushing.";
pub const NOTHING_TO_PUSH: &str = "No local commits to push.";
pub const REQUEST_DETACHED: &str = "Detached HEAD: check out a branch before creating a {long}.";
pub const REQUEST_NO_ORIGIN: &str = "Add an \"origin\" remote before creating a {long}.";
pub const REQUEST_EMPTY: &str = "No local commits to include in a {long}.";
pub const REQUEST_BEHIND: &str = "Branch is behind upstream. Pull/rebase before creating a {long}.";
pub const NO_REF: &str = "Create and checkout a ref before pushing or opening a {long}.";
pub const UP_TO_DATE: &str = "Branch is up to date. No action needed.";
pub const DIVERGED: &str = "Branch has diverged from upstream. Rebase/merge first.";
pub const CANNOT_WRITE: &str = "This connection cannot change source control.";

pub const DEFAULT_COMMIT_PUSH: &str = "Commit & push to default ref?";
pub const DEFAULT_COMMIT_PUSH_DETAIL: &str = "This action will commit and push changes on \"{branch}\". You can continue on this ref or create a feature ref and run the same action there.";
pub const COMMIT_PUSH_TO: &str = "Commit & push to {branch}";
pub const DEFAULT_PUSH: &str = "Push to default ref?";
pub const DEFAULT_PUSH_DETAIL: &str = "This action will push local commits on \"{branch}\". You can continue on this ref or create a feature ref and run the same action there.";
pub const PUSH_TO: &str = "Push to {branch}";
pub const DEFAULT_COMMIT_REQUEST: &str = "Commit, push & create {short} from default ref?";
pub const DEFAULT_COMMIT_REQUEST_DETAIL: &str = "This action will commit, push, and create a {long} on \"{branch}\". You can continue on this ref or create a feature ref and run the same action there.";
pub const COMMIT_PUSH_CREATE: &str = "Commit, push & create {short}";
pub const DEFAULT_REQUEST: &str = "Push & create {short} from default ref?";
pub const DEFAULT_REQUEST_DETAIL: &str = "This action will push local commits and create a {long} on \"{branch}\". You can continue on this ref or create a feature ref and run the same action there.";
pub const NO_BRANCH_NAME_CLEAN: &str = "There are no changes to commit, so a feature branch can't be named. Create a branch yourself or continue on {branch}.";
pub const NO_BRANCH_NAME_NO_COMMIT: &str = "This action doesn't commit your changes, so a feature branch can't be named. Create a branch yourself or continue on {branch}.";
pub const ABORT: &str = "Abort";
pub const ON_FEATURE_BRANCH: &str = "Check out feature branch & continue";

pub const INITIALIZE: &str = "Initialize Git";
pub const INITIALIZING: &str = "Initializing...";
pub const INITIALIZE_FAILED: &str = "Git initialization failed";
pub const OPTIONS: &str = "Git action options";
pub const PUBLISH_MENU: &str = "Publish repository...";
pub const DETACHED: &str =
    "Detached HEAD: create and check out a branch to enable push and {long} actions.";
pub const BEHIND: &str = "Behind upstream. Pull/rebase first.";
pub const PULLING: &str = "Pulling latest changes...";
pub const STARTING: &str = "Starting source control action...";
pub const RUNNING_HOOK: &str = "Running {hook}...";
pub const PULL_FAILED: &str = "Pull failed";
pub const PULLED: &str = "Pulled";
pub const ALREADY_UP_TO_DATE: &str = "Already up to date";
pub const PULLED_FROM: &str = "Updated {ref} from {upstream}";
pub const PULLED_FROM_UPSTREAM: &str = "Updated {ref} from upstream";
pub const SYNCHRONIZED: &str = "{ref} is already synchronized.";
pub const ACTION_FAILED: &str = "Action failed";
pub const ACTION_STOPPED: &str = "Source control action failed.";
pub const CREATED_REQUEST: &str = "Created {short}";

pub const COMMIT_TITLE: &str = "Commit changes";
pub const COMMIT_DETAIL: &str =
    "Review and confirm your commit. Leave the message blank to auto-generate one.";
pub const FOLDER: &str = "Folder";
pub const BRANCH: &str = "Branch";
pub const DETACHED_HEAD: &str = "(detached HEAD)";
pub const DEFAULT_BRANCH: &str = "Default branch";
pub const FILES: &str = "Files";
pub const FILES_CHOSEN: &str = "({selected} of {total})";
pub const INCLUDE_ALL: &str = "Include all files";
pub const INCLUDE: &str = "Include {path}";
pub const EDIT: &str = "Edit";
pub const DONE: &str = "Done";
pub const NONE: &str = "none";
pub const EXCLUDED: &str = "Excluded";
pub const OPEN_IN_EDITOR: &str = "Open {path} in editor";
pub const CANNOT_OPEN: &str = "Unable to open file";
pub const NO_EDITOR: &str = "Editor opening is unavailable.";
pub const MESSAGE: &str = "Commit message (optional)";
pub const MESSAGE_HINT: &str = "Leave empty to auto-generate";
pub const CANCEL: &str = "Cancel";
pub const COMMIT_ON_NEW_BRANCH: &str = "Commit on new branch";

pub const PUBLISH_DETAIL: &str = "Pick where to host it, then point us at a repo to push to.";
pub const PROVIDER: &str = "Provider";
pub const REPOSITORY: &str = "Repository";
pub const SETUP_REQUIRED: &str = "Setup Required";
pub const PROVIDER_UNKNOWN: &str =
    "Provider status unavailable. Open Settings -> Source control & issues and rescan.";
pub const PROVIDER_SIGNED_OUT: &str =
    "{provider} is not authenticated. Open Settings -> Source control & issues for setup guidance.";
pub const YOUR_SERVER: &str = "your server";
pub const VISIBILITY: &str = "Visibility";
pub const PRIVATE: &str = "Private";
pub const PRIVATE_DETAIL: &str = "Only invited people";
pub const PUBLIC: &str = "Public";
pub const PUBLIC_DETAIL: &str = "Anyone on the web";
pub const ADVANCED: &str = "Advanced";
pub const REMOTE_NAME: &str = "Remote";
pub const PROTOCOL: &str = "Protocol";
pub const PUBLISHING: &str = "Publishing repository to {provider}...";
pub const PUBLISH_FAILED: &str = "Publish failed";
pub const PUBLISHED: &str = "Repository published";
pub const REPOSITORY_CREATED: &str = "Repository created";
pub const PUBLISHED_DETAIL: &str = "{branch} is now live on {provider}.";
pub const CREATED_DETAIL: &str =
    "Remote \"{remote}\" is set up. Make a commit and push it to share your code.";
pub const OPEN_ON: &str = "Open on {provider}";
pub const BACK: &str = "Back";
pub const NEXT: &str = "Next";
pub const PUBLISH_NOW: &str = "Publish";
pub const PUBLISHING_NOW: &str = "Publishing...";

pub const CURRENT_CHECKOUT: &str = "Current checkout";
pub const NEW_WORKTREE: &str = "New worktree";
pub const CURRENT_WORKTREE: &str = "Current worktree";
pub const LOCAL_CHECKOUT: &str = "Local checkout";
pub const PREVIOUS_WORKTREE: &str = "Previous worktree";
pub const PREVIOUS_WORKTREE_ON: &str = "Previous worktree ({branch})";
pub const WORKSPACE: &str = "Workspace";
pub const SELECT_REF: &str = "Select ref";
pub const FROM: &str = "From {branch}";
pub const FROM_REMOTE: &str = "From {branch} (remote)";
pub const SEARCH_REFS: &str = "Search refs...";
pub const NO_REFS: &str = "No refs found.";
pub const LOADING_REFS: &str = "Loading refs...";
pub const LOADING_MORE_REFS: &str = "Loading more refs...";
pub const SHOWING_REFS: &str = "Showing {shown} of {total} refs";
pub const CREATE_REF: &str = "Create new ref \"{name}\"";
pub const BADGE_CURRENT: &str = "current";
pub const BADGE_WORKTREE: &str = "worktree";
pub const BADGE_REMOTE: &str = "remote";
pub const BADGE_DEFAULT: &str = "default";
pub const START_FROM_REMOTE: &str = "Start from remote";
pub const START_FROM_REMOTE_LABEL: &str = "Start worktree from remote";
pub const START_FROM_REMOTE_DETAIL: &str = "Uses the latest commit of the base branch’s tracked remote branch, even if its name differs. Otherwise uses the same-named branch on origin. Uses your local branch if that remote branch is missing.";
pub const TURN_IS_RUNNING: &str = "Stop the current turn to switch worktrees.";
pub const COPY_BRANCH: &str = "Copy branch name";
pub const SWITCH_FAILED: &str = "Failed to switch ref.";
pub const CREATE_FAILED: &str = "Failed to create and switch ref.";
pub const UNAVAILABLE: &str = "Action unavailable";
pub const CANNOT_CHANGE_BRANCH: &str = "This connection cannot change the thread's branch.";

pub const NO_PROJECT: &str = "No project";
pub const NEW_THREAD: &str = "New thread";
pub const CHANGE_PROJECT: &str = "Change project";
pub const OPEN_PARENT: &str = "Open parent thread: {title}";
pub const THREAD_ACTIONS: &str = "Thread actions for {title}";
pub const THREAD_TITLE: &str = "Thread title";
pub const EMPTY_TITLE: &str = "Thread title cannot be empty";
pub const RENAME_FAILED: &str = "Failed to rename thread";
pub const PARENT_THREAD: &str = "Parent thread";
pub const LINK_ORIGIN: &str = "From {origin}";
pub const LINK_ORIGIN_DETAIL: &str =
    "Started by an agent on {origin} through a linked environment.";
pub const PROJECT_SETTINGS: &str = "Project settings";
pub const SEARCH_PROJECTS: &str = "Search projects...";
pub const NO_MATCHING_PROJECTS: &str = "No matching projects.";
pub const ADD_PROJECT: &str = "Add project";

pub const RUN_ON: &str = "Run on";
pub const THIS_DEVICE: &str = "This device";
pub const MACHINE_FAILED: &str = "Could not switch machine";

/// Under the message box.
pub const DETACHED_LABEL: &str = "Detached HEAD";
pub const NOT_A_REPOSITORY: &str = "Not a Git repository";
