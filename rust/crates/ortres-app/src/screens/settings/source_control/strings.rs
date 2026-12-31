//! Copy for Settings → Source control, from the web app: `SourceControlSettings.tsx` and the
//! account, sign-in, host and token parts beside it, `IssueTrackerSettings.tsx`,
//! `SourceControlWritingSettings.tsx` and `ProjectDefaultsSettings.tsx`.

pub const REPOSITORIES: &str = "Repositories";
pub const AUTO_PULL: &str = "Automatically pull";
pub const AUTO_PULL_ABOUT: &str = "Keeps the default branch current when the checkout has no local changes or commits. Projects can override it.";
pub const RESET_AUTO_PULL: &str = "Reset default automatic pull to default";
pub const AGENT_CREDITS: &str = "Remove agent credits when merging";
pub const AGENT_CREDITS_ABOUT: &str = "Remove recognized agent credit lines from merge and squash messages on hosts that support it, keeping human co-authors. Includes auto-merge. Excludes merge queues, stack merges, and existing commits.";
pub const RESET_AGENT_CREDITS: &str = "Reset agent credit removal to default";
pub const MERGE_METHOD: &str = "Default merge method";
pub const MERGE_METHOD_ABOUT: &str = "Pull requests start with this method. Last selected reuses whatever you chose most recently on this device.";
pub const RESET_MERGE_METHOD: &str = "Reset default merge method to default";
pub const MERGE_METHODS: [(&str, &str); 4] = [
    ("last", "Last selected"),
    ("merge", "Merge"),
    ("squash", "Squash and merge"),
    ("rebase", "Rebase and merge"),
];

pub const SERVER_ENVIRONMENT: &str = "Server environment";
pub const VERSION_CONTROL: &str = "Version Control";
pub const PROVIDERS: &str = "Source control providers";
pub const RESCAN: &str = "Rescan server environment";
pub const RESCAN_TOOLTIP: &str = "Rescan Git and hosting integrations";
pub const SCAN: &str = "Scan";
pub const SCAN_FAILED: &str = "Could not scan the server environment";
pub const NOTHING_DETECTED: &str = "Nothing detected yet";
pub const INSTALL_GIT: &str = "Install Git on the server, add optional hosting integrations or credentials your workspace needs, then rescan.";
pub const OFFER_TOOLTIP: &str = "Offer when adding or publishing a project";
pub const NOT_AUTHENTICATED: &str = "Not authenticated";
pub const COMING_SOON: &str = "Coming Soon";
pub const REVEAL_ACCOUNT: &str = "Click to reveal account";
pub const HIDE_ACCOUNT: &str = "Click to hide account";
pub const AUTHENTICATED_AS: &str = "Authenticated as";
pub const OWN_CREDENTIALS: &str = "Or use your own credentials";

pub const SIGNED_IN: &str = "Signed in";
pub const SIGNED_IN_AS: &str = "Signed in as";
pub const TOKEN_OVERRIDES: &str =
    "Signed in, but the token saved below is used while it can be read.";
pub const SIGN_OUT: &str = "Sign out";
pub const APPROVE_APP: &str = "Approve the app on GitHub to finish signing in.";
pub const CANCEL: &str = "Cancel";
pub const HIGHER_LIMIT: &str =
    "A far higher GitHub API rate limit than a personal token or gh login.";
pub const TRY_AGAIN: &str = "Try again";
pub const SIGN_IN: &str = "Sign in with GitHub";
pub const COPY_CODE: &str = "Copy code";
pub const COPY_AND_OPEN: &str = "Copy code & open GitHub";
pub const APP_REACH: &str =
    "Reaches repositories in accounts and organizations that installed the app.";
pub const INSTALL_APP: &str = "Install on an organization";
pub const MANAGE_APP: &str = "Manage on GitHub";

pub const ACCOUNT: &str = "Account";
pub const USE_ACTIVE_LOGIN: &str = "Use active login";
pub const HIDDEN_ACCOUNT: &str = "••••••••";

pub const CREATE_TOKEN: &str = "Create a token";
pub const HOST: &str = "Host";
pub const TOKEN: &str = "Token";
pub const SAVE: &str = "Save";
pub const REMOVE: &str = "Remove";
pub const SAVED_SECRET: &str = "Saved. Enter a new value to replace it.";

pub const ISSUE_TRACKERS: &str = "Issue trackers";
pub const TRACKERS_FAILED: &str = "Could not load issue trackers";
pub const RETRY: &str = "Retry";
pub const CREDENTIAL_REJECTED: &str = "Credential rejected";
pub const REJECTED: &str = "The saved credential was rejected.";
pub const SERVER_URL: &str = "Server URL";
pub const URL_EXAMPLE: &str = "https://example.com";
pub const STORED_ON_SERVER: &str = "Stored on the server.";
pub const CREATE_ONE: &str = "Create one";
pub const PROJECTS: &str = "Projects";
pub const NOT_BOUND: &str = "Not bound";
pub const ANOTHER_ACCOUNT: &str = "Another account";
pub const ADD_ACCOUNT: &str = "Add account";

pub const COMMITS_AND_PULL_REQUESTS: &str = "Commits & pull requests";
pub const WRITING: &str = "Commit and pull request writing";
pub const RESET_WRITING: &str = "Reset commit and pull request writing to default";
pub const MODES: [(&str, &str, &str); 3] = [
    (
        "repo_conventions",
        "Repository conventions",
        "Commit messages and pull request titles and descriptions match each project's history.",
    ),
    (
        "conventional_commits",
        "Conventional Commits",
        "Conventional Commit prefixes, with short pull request titles and descriptions.",
    ),
    (
        "custom",
        "Custom instructions",
        "Your instructions shape commit messages and pull request titles and descriptions.",
    ),
];
pub const CUSTOM_LABEL: &str = "Custom commit and pull request instructions";
pub const CUSTOM_EXAMPLE: &str =
    "Keep commit subjects under 60 characters. Keep pull request descriptions short and plain.";
pub const REVIEW_GUIDES: &str = "Review guides (beta)";
pub const REVIEW_GUIDES_ABOUT: &str = "Add a Guide tab to pull requests. An agent explains the changes and points out decisions that need review.";
pub const GUIDE_MODEL: &str = "Review guide model";
pub const GUIDE_MODEL_ABOUT: &str = "Must be a coding agent: it reads the pull request over many steps. Off uses the writer model, or Codex or Claude if that model is a text generator.";
pub const SEPARATE_GUIDE_MODEL: &str = "Use a separate review guide model";
pub const GUIDE_INSTRUCTIONS: &str = "Review guide instructions";
pub const GUIDE_INSTRUCTIONS_ABOUT: &str = "Your preferences for review guides: what to show first, dwell on, or skip. The guide's format and coverage stay the same.";
pub const GUIDE_INSTRUCTIONS_EXAMPLE: &str = "Show service interfaces before implementations. Skip test files unless they change behavior. Keep summaries to two sentences.";
pub const RESET_GUIDE_INSTRUCTIONS: &str = "Reset review guide instructions to default";
pub const TEMPLATES: &str = "Follow pull request templates";
pub const TEMPLATES_ABOUT: &str = "Use the repository's pull request template when it has one.";
pub const RESET_TEMPLATES: &str = "Reset pull request templates to default";
pub const WRITER_MODEL: &str = "Source control writer model";
pub const WRITER_MODEL_ABOUT: &str = "Model for commit messages, pull request text, and branch or bookmark names. When disabled, use the text generation model configured for this environment.";
pub const SEPARATE_WRITER_MODEL: &str = "Use a separate source control writer model";
pub const NO_WRITERS: &str = "No text generation providers available.";

pub fn toggle_details(label: &str) -> String {
    format!("Toggle {label} details")
}
pub fn offer(label: &str) -> String {
    format!("Offer {label} when adding or publishing a project")
}
pub fn not_saved(label: &str) -> String {
    format!("Could not save {label} settings")
}
pub fn expires(time: &str) -> String {
    format!("Waiting for approval · code expires at {time}")
}
pub fn enter_url_first(tracker: &str) -> String {
    format!("Enter your {tracker} server URL first.")
}
pub fn base_url_of(tracker: &str) -> String {
    format!("Base URL of your self-hosted {tracker} instance.")
}
pub fn disconnect(tracker: &str) -> String {
    format!("Disconnect {tracker}")
}
pub fn second_account(tracker: &str) -> String {
    format!("Connect a second {tracker} workspace or user.")
}
pub fn new_account(tracker: &str) -> String {
    format!("For the new {tracker} account.")
}
pub fn pick_scopes(tracker: &str, scope: &str) -> String {
    format!(
        "Pick one or more {tracker} {scope}s for each project. Their issues list beside the repository's own, and agents file new issues in the first one unless asked for another."
    )
}
