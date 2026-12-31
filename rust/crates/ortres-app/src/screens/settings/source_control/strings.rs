//! Copy for Settings â†’ Source control, copied verbatim from the web app:
//! `SourceControlSettings.tsx`, `SourceControlAccountSettings.tsx`,
//! `SourceControlTokenSettings.tsx`, `SourceControlWritingSettings.tsx`,
//! `PullRequestRoutingSettings.tsx`, `RedactedSensitiveText.tsx` and
//! `packages/client-runtime/src/contractLabels.ts`.

pub const REQUEST_FAILED: &str = "The request failed.";
pub const SERVER_ENVIRONMENT: &str = "Server environment";
pub const VERSION_CONTROL: &str = "Version Control";
pub const SOURCE_CONTROL_PROVIDERS: &str = "Source control providers";
pub const RESCAN_SERVER_ENVIRONMENT: &str = "Rescan server environment";
pub const RESCAN_GIT_AND_HOSTING: &str = "Rescan Git and hosting integrations";
pub const SCAN: &str = "Scan";
pub const CONNECT_ENVIRONMENT_TO_INSPECT: &str =
    "Connect an environment to inspect its version control tools and hosting integrations.";
pub const COULD_NOT_SCAN_SERVER_ENVIRONMENT: &str = "Could not scan the server environment";
pub const NOTHING_DETECTED_YET: &str = "Nothing detected yet";
pub const INSTALL_GIT_ON_SERVER: &str = "Install Git on the server, add optional hosting integrations or credentials your workspace needs, then rescan.";
pub const OFFER_PROVIDER_WHEN_ADDING: &str = "Offer when adding or publishing a project";
pub const OFFER_PROVIDER_LABEL: &str = "Offer {label} when adding or publishing a project";
pub const TOGGLE_PROVIDER_DETAILS: &str = "Toggle {label} details";
pub const AUTHENTICATED: &str = "Authenticated";
pub const NOT_AUTHENTICATED: &str = "Not authenticated";
pub const STATUS_UNKNOWN: &str = "Status unknown";
pub const COMING_SOON: &str = "Coming Soon";
pub const CLICK_TO_REVEAL_ACCOUNT: &str = "Click to reveal account";
pub const CLICK_TO_HIDE_ACCOUNT: &str = "Click to hide account";
pub const TOGGLE_SOURCE_CONTROL_ACCOUNT_VISIBILITY: &str =
    "Toggle source control account visibility";
pub const HIDDEN_ACCOUNT: &str = "Hidden account";
pub const SUPPORT_COMING_SOON: &str = "Support for {label} is coming soon.";
pub const NOT_AVAILABLE_ON_SERVER: &str = "Not available on this server: {hint}";
pub const AUTHENTICATED_AS: &str = "Authenticated as {account}";
pub const AVAILABLE_HINT: &str = "Available. {hint}";
pub const EVERY_HOST_TURNED_OFF: &str = "Every {label} host is turned off.";
pub const NOT_AUTHENTICATED_ON_SERVER: &str = "{label} is not authenticated on this server. Sign in or configure credentials using the {executable} tool on the server host to enable change request features.";
pub const COULD_NOT_VERIFY: &str = "Could not verify {label}. {detail}";
pub const AVAILABLE: &str = "Available";
pub const OR_USE_OWN_CREDENTIALS: &str = "Or use your own credentials";
pub const GIT_INSTALL_HINT: &str = "Install Git on the server, add optional hosting integrations or credentials your workspace needs, then rescan.";

pub const SIGN_IN_WITH: &str =
    "Sign in with {command} on the server host, then rescan to choose accounts here.";
pub const CHOOSE_CLI_LOGIN: &str =
    "Choose which {cli} login each {label} host uses, or turn a host off.";
pub const HIDE_ACCOUNTS: &str = "Hide {label} accounts";
pub const REVEAL_ACCOUNTS: &str = "Reveal {label} accounts";
pub const SIGNED_IN_AS: &str = "Signed in as";
pub const ACCOUNT: &str = "Account";
pub const ACCOUNT_NUMBER: &str = "Account {number}";
pub const ACCOUNT_FOR_HOST: &str = "{label} account for {host}";
pub const ACTIVE_ACCOUNT_LABEL: &str = "Active {cli} account";
pub const ACTIVE_ACCOUNT_WITH_LOGIN: &str = "Active {cli} account ({account})";
pub const USE_ACTIVE_LOGIN: &str = "Use active login";
pub const USE_LABEL_ON_HOST: &str = "Use {label} on {host}";
pub const CHOSEN_LOGIN_NOT_SIGNED_IN: &str =
    "The chosen login is no longer signed in, so the active {cli} login is used.";
pub const CANNOT_BE_USED: &str = "{account} can't be used: {reason}";
pub const CLI_REPORTS_INVALID_LOGIN: &str = "{cli} reports this login as invalid.";
pub const ENVIRONMENT_OVERRIDES: &str =
    "{env} is set on the server, so it overrides the account chosen here until it is unset.";

pub const TOKEN_USED_BEFORE: &str = "A token saved here is used before {env} and the {cli} login, so {label} works without the {cliLabel}. Give it {tokenAccess}.";
pub const CREATE_A_TOKEN: &str = "Create a token";
pub const HOST: &str = "Host";
pub const TOKEN: &str = "Token";
pub const HOST_TOKEN: &str = "{host} token";
pub const NO_TOKEN_SAVED: &str = "No token saved; the server uses {env} or the {cli} login.";
pub const SAVED_FOR_HOSTS: &str = "Saved for {hosts}.";
pub const SAVE: &str = "Save";
pub const REMOVE: &str = "Remove";
pub const GITHUB_TOKEN_ACCESS: &str = "read and write access to pull requests and contents";

pub const COMMITS_AND_PULL_REQUESTS: &str = "Commits & pull requests";
pub const COMMIT_AND_PR_WRITING: &str = "Commit and pull request writing";
pub const REPOSITORY_CONVENTIONS: &str = "Repository conventions";
pub const REPOSITORY_CONVENTIONS_DESCRIPTION: &str =
    "Commit messages and pull request titles and descriptions match each project's history.";
pub const CONVENTIONAL_COMMITS: &str = "Conventional Commits";
pub const CONVENTIONAL_COMMITS_DESCRIPTION: &str =
    "Conventional Commit prefixes, with short pull request titles and descriptions.";
pub const CUSTOM_INSTRUCTIONS: &str = "Custom instructions";
pub const CUSTOM_INSTRUCTIONS_DESCRIPTION: &str =
    "Your instructions shape commit messages and pull request titles and descriptions.";
pub const MIXED: &str = "Mixed";
pub const CUSTOM_INSTRUCTIONS_FOR_ALL: &str =
    "Custom commit and pull request instructions for all selected environments";
pub const WRITE_INSTRUCTIONS_FOR_SELECTED: &str =
    "Write the instructions each selected environment should use.";
pub const APPLY_INSTRUCTIONS_TO_ALL: &str = "Apply instructions to all";
pub const WRITE_CUSTOM_INSTRUCTIONS_FOR_ALL: &str = "Write custom instructions for all";
pub const CUSTOM_COMMIT_AND_PR_INSTRUCTIONS: &str = "Custom commit and pull request instructions";
pub const CUSTOM_INSTRUCTIONS_PLACEHOLDER: &str =
    "Keep commit subjects under 60 characters. Keep pull request descriptions short and plain.";
pub const RESET_WRITING: &str = "Reset commit and pull request writing to default";
pub const REVIEW_GUIDES: &str = "Review guides";
pub const REVIEW_GUIDES_DESCRIPTION: &str = "Add a Guide tab to pull requests. An agent explains the changes and points out decisions that need review.";
pub const REVIEW_GUIDE_MODEL: &str = "Review guide model";
pub const REVIEW_GUIDE_MODEL_DESCRIPTION: &str = "Must be a coding agent: it reads the pull request over many steps. Off uses the writer model, or Codex or Claude if that model is a text generator.";
pub const CONNECT_ENV_REVIEW_GUIDE_MODEL: &str =
    "Connect an environment to choose its review guide model.";
pub const USE_SEPARATE_REVIEW_GUIDE_MODEL: &str = "Use a separate review guide model";
pub const REVIEW_GUIDE_MODEL_NOT_SAVED: &str = "Review guide model not saved";
pub const REVIEW_GUIDE_INSTRUCTIONS: &str = "Review guide instructions";
pub const REVIEW_GUIDE_INSTRUCTIONS_DESCRIPTION: &str = "Your preferences for review guides: what to show first, dwell on, or skip. The guide's format and coverage stay the same.";
pub const REVIEW_GUIDE_INSTRUCTIONS_PLACEHOLDER: &str = "Show service interfaces before implementations. Skip test files unless they change behavior. Keep summaries to two sentences.";
pub const REVIEW_GUIDE_INSTRUCTIONS_MIXED_PLACEHOLDER: &str =
    "Mixed. Enter instructions to apply to all selected targets.";
pub const RESET_REVIEW_GUIDE_INSTRUCTIONS: &str = "Reset review guide instructions to default";
pub const FOLLOW_CHANGE_REQUEST_TEMPLATES: &str =
    "Use the repository's pull request template when it has one.";
pub const FOLLOW_TEMPLATES_LABEL: &str = "Follow pull request templates";
pub const RESET_PR_TEMPLATES: &str = "Reset pull request templates to default";
pub const SOURCE_CONTROL_WRITER_MODEL: &str = "Source control writer model";
pub const SOURCE_CONTROL_WRITER_MODEL_DESCRIPTION: &str = "Model for commit messages, pull request text, and branch or bookmark names. When disabled, use the text generation model configured for this environment.";
pub const CONNECT_ENV_WRITER_MODEL: &str =
    "Connect an environment to choose its source control writer model.";
pub const NO_TEXT_GENERATION_PROVIDERS: &str = "No text generation providers available.";
pub const SOURCE_CONTROL_WRITER_MODEL_NOT_SAVED: &str = "Source control writer model not saved";
pub const USE_SEPARATE_WRITER_MODEL: &str = "Use a separate source control writer model";
pub const WRITER_MODEL_NOT_SAVED: &str = "Writer model not saved";

pub const PR_ROUTING_OFF: &str = "Off";
pub const PR_ROUTING_READ: &str = "Read PRs";
pub const PR_ROUTING_READ_WRITE: &str = "Read and act";
pub const PR_ROUTING_SUMMARY_READ: &str = "{machines} read PRs";
pub const PR_ROUTING_SUMMARY_READ_WRITE: &str = "{machines} read and act";
pub const PR_ROUTING_DESCRIPTION: &str = "Machines you trust here can read PR data through each other's source control access. Enable both machines. Read and act may use broader permissions than the machine that owns them. This applies only to this device.";
pub const PR_ROUTING_ARIA: &str = "{environment} pull request routing";
pub const PR_ROUTING_SAVE_FAILED: &str = "Could not save pull request routing permission";
pub const PR_ROUTING_TITLE: &str = "Pull request sharing";

pub const SEARCH_SOURCE_CONTROL: &str = "source-control";
pub const SEARCH_WRITING_STYLE: &str = "source-control-writing-style";
pub const SEARCH_REVIEW_GUIDES: &str = "review-guides";
pub const SEARCH_REVIEW_GUIDE_MODEL: &str = "review-guide-model";
pub const SEARCH_REVIEW_GUIDE_INSTRUCTIONS: &str = "review-guide-instructions";
pub const SEARCH_FOLLOW_TEMPLATES: &str = "follow-change-request-templates";
pub const SEARCH_WRITER_MODEL: &str = "source-control-writer-model";
pub const SEARCH_PR_ROUTING: &str = "pull-request-routing";

pub const MODE_LABELS: [&str; 3] = [
    REPOSITORY_CONVENTIONS,
    CONVENTIONAL_COMMITS,
    CUSTOM_INSTRUCTIONS,
];
pub const MODE_DESCRIPTIONS: [&str; 3] = [
    REPOSITORY_CONVENTIONS_DESCRIPTION,
    CONVENTIONAL_COMMITS_DESCRIPTION,
    CUSTOM_INSTRUCTIONS_DESCRIPTION,
];
