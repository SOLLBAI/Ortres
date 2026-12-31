//! Copy for Settings → About and the open-source notices, copied verbatim from the web app.

pub const ABOUT: &str = "About";
pub const APP: &str = "App";
pub const ORGANIZATION: &str = "Organization";
pub const ORGANIZATION_DESCRIPTION: &str =
    "This environment is managed by {organization}. Some settings and features follow its policy.";
pub const GET_HELP: &str = "Get help";
pub const VERSION: &str = "Version";
pub const COPY_VERSION: &str = "Copy version";
pub const COPY_VERSION_LABEL: &str = "Copy version {version}";
pub const COPY_VERSION_TITLE: &str = "Clipboard API is unavailable while copying version.";
pub const COPY_VERSION_FAILED: &str = "Failed to copy version to the clipboard.";
pub const COULD_NOT_COPY_VERSION: &str = "Could not copy version";
pub const CURRENT_VERSION_DESCRIPTION: &str = "Current version of the application.";
pub const CHECK_FOR_UPDATES: &str = "Check for Updates";
pub const CHECKING: &str = "Checking…";
pub const DOWNLOADING: &str = "Downloading…";
pub const UP_TO_DATE: &str = "Up to Date";
pub const DOWNLOAD: &str = "Download";
pub const INSTALL: &str = "Install";
pub const UPDATE_AVAILABLE: &str = "Update available.";
pub const COULD_NOT_CHECK_UPDATES: &str = "Could not check for updates";
pub const UPDATES_UNAVAILABLE: &str = "Automatic updates are not available in this build.";
pub const LEGAL: &str = "Legal";
pub const PRIVACY_POLICY: &str = "Privacy policy";
pub const PRIVACY_DESCRIPTION: &str = "How we handle your data.";
pub const VIEW_POLICY: &str = "View policy";
pub const OPEN_SOURCE_LICENSES: &str = "Open source licenses";
pub const LICENSES_DESCRIPTION: &str =
    "Notices for dependencies, assets, and optional tools used by Ortres.";
pub const VIEW_LICENSES: &str = "View licenses";
pub const WELCOME_PAGE: &str = "Welcome page";
pub const WELCOME_DESCRIPTION: &str = "See your agents, import projects, and set up your phone.";
pub const OPEN: &str = "Open";
pub const THIRD_PARTY_NOTICES: &str = "Third-party notices";
pub const LICENSES_UNAVAILABLE: &str = "Open-source notices are unavailable";
pub const TRY_AGAIN: &str = "Try again";
pub const LOADING_LICENSES: &str = "Loading open-source notices…";
pub const NO_MATCHING_LICENSES: &str = "No licenses match that search.";
pub const SEARCH_LICENSES: &str = "Search licenses";
pub const SEARCH_OPEN_SOURCE_LICENSES: &str = "Search open-source licenses";
pub const VIEW_PROJECT_SOURCE: &str = "View project source for {name}";
pub const PROJECT_SOURCE: &str = "Project source";
pub const MANIFEST_REQUEST_FAILED: &str =
    "The license manifest request failed with status {status}.";
pub const MANIFEST_COULD_NOT_LOAD: &str = "The license manifest could not load.";
pub const MANIFEST_TOO_LONG: &str = "The license manifest took too long to load.";
pub const LICENSE_ENTRY_NOT_OBJECT: &str = "License entry {number} is not an object.";
pub const LICENSE_ENTRY_INVALID: &str = "License entry {number} has an invalid shape.";
pub const LICENSE_MANIFEST_BAD_FORMAT: &str =
    "The open-source license manifest has an unsupported format.";
pub const LICENSE_MANIFEST_DUPLICATE: &str =
    "The open-source license manifest contains a duplicate entry: {key}";
pub const LICENSE_COUNTS: &str = "{filtered} of {total}";
pub const BUNDLE_ANDROID: &str = "Android";
pub const BUNDLE_ASSETS: &str = "Assets";
pub const BUNDLE_DESKTOP: &str = "Desktop";
pub const BUNDLE_DEVICE_TOOLS: &str = "Device tools";
pub const BUNDLE_IOS: &str = "iOS";
pub const BUNDLE_MOBILE: &str = "Mobile";
pub const BUNDLE_SERVER: &str = "Server";
pub const BUNDLE_WEB: &str = "Web";
pub const CONNECT_DISCONNECTED: &str = "Connect an environment to view its settings and access.";
pub const CHECKING_ACCESS: &str = "Checking access…";
pub const NO_ACCESS_FALLBACK: &str = "The license manifest could not load.";
pub const MOBILE_APP: &str = "Mobile app";
pub const MOBILE_APP_DESCRIPTION: &str = "Connect to your server from your phone or tablet.";
pub const IPHONE_AND_IPAD: &str = "iPhone and iPad";
pub const ANDROID: &str = "Android";
pub const DANGER: &str = "Danger";
pub const UNINSTALL: &str = "Uninstall Ortres";
pub const UNINSTALL_DESCRIPTION: &str = "Permanently remove Ortres, its background service, CLI command, databases, settings, caches, and local data from this computer.";
pub const UNINSTALL_TITLE: &str = "Uninstall Ortres completely?";
pub const UNINSTALL_BODY: &str = "This permanently deletes Ortres from this computer, including all local threads, databases, settings, caches, preferences, background services, and the CLI command. Your project repositories on disk are not touched.";
pub const SCANNING_FILES: &str = "Scanning installed files…";
pub const ITEMS_TO_REMOVE: &str = "Items to be removed:";
pub const BACKGROUND_SERVICE: &str = "Background service (stopped and unregistered)";
pub const CLI_COMMAND: &str = "CLI command: {path}";
pub const DEVELOPMENT_MODE: &str =
    "Running in development mode: your source checkout will not be deleted.";
pub const TYPE_TO_CONFIRM: &str = "Type {phrase} to confirm:";
pub const CANCEL: &str = "Cancel";
pub const UNINSTALL_COMPLETELY: &str = "Uninstall completely";
pub const UNINSTALLING: &str = "Uninstalling…";
/// As `apps/web/src/legalLinks.ts` has it.
pub const PRIVACY_POLICY_URL: &str =
    "https://github.com/SOLLBAI/Ortres/blob/main/docs/user/network-calls.md";
