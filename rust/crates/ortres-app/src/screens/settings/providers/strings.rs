//! The words of the providers page, as in `ProviderSettingsPanel.tsx`, `ProviderInstanceCard.tsx`,
//! `ProviderModelsSection.tsx`, `ProviderAuthenticationSection.tsx`, `UsageProviderSettings.tsx`,
//! the add dialogs and `providerStatus.ts`.

pub const PROVIDERS: &str = "Providers";
pub const ADD_PROVIDER: &str = "Add provider";
pub const REFRESH: &str = "Refresh provider status";
pub const REFRESHING: &str = "Refreshing providers";
pub const LIMITED_PERMISSIONS: &str = "Limited permissions";
pub const NO_PROVIDERS: &str = "No providers configured.";
pub const CANCEL: &str = "Cancel";
pub const REMOVE: &str = "Remove";
pub const NONE: &str = "None";

pub const CUSTOM_API_ENDPOINT: &str = "Custom API endpoint";
pub const CHECKING_STATUS: &str = "Checking provider status";
pub const WAITING_FOR_REPORT: &str =
    "Waiting for the server to report installation and authentication details.";
pub const DISABLED: &str = "Disabled";
pub const DISABLED_DETAIL: &str =
    "This provider is installed but disabled for new sessions in Ortres.";
pub const NOT_FOUND: &str = "Not found";
pub const NOT_FOUND_DETAIL: &str = "CLI not detected on PATH.";
pub const NOT_AUTHENTICATED: &str = "Not authenticated";
pub const AUTHENTICATED: &str = "Authenticated";
pub const SIGN_IN_NOT_CHECKED: &str = "Installed · Sign-in not checked";
pub const NEEDS_ATTENTION: &str = "Needs attention";
pub const NEEDS_ATTENTION_DETAIL: &str =
    "The provider is installed, but the server could not fully verify it.";
pub const UNAVAILABLE: &str = "Unavailable";
pub const UNAVAILABLE_DETAIL: &str = "The provider failed its startup checks.";
pub const AVAILABLE: &str = "Available";

pub const LIMITED_SUPPORT: &str = "Limited support";
pub const UNSUPPORTED_VERSION: &str = "Unsupported version";
pub const KNOWN_BROKEN_VERSION: &str = "Known broken version";
pub const UPDATE_FOR_SUPPORT: &str = "Update for full support.";
pub const UPDATE_AVAILABLE: &str = "Update available";
pub const UPDATE_LATEST: &str = "Update available: install the latest provider version.";
pub const UPDATE_NOW: &str = "Update now";
pub const UPDATING: &str = "Updating";
pub const STARTING_UPDATE: &str = "Starting update";
pub const COPY_COMMAND: &str = "Copy command";
pub const UPDATE_MANUALLY: &str = "or, update manually using";

pub const STATUS: &str = "Status";
pub const DISPLAY_NAME: &str = "Display name";
pub const INSTANCE_LABEL: &str = "Instance label";
pub const ACCENT_COLOR: &str = "Accent color";
pub const ACCENT_COLOR_DESCRIPTION: &str = "Optional marker shown in the picker.";
pub const INFERENCE_SERVER: &str = "Inference server";
pub const INFERENCE_SERVER_DESCRIPTION: &str =
    "The registered server this instance's models run on. Manage servers in Settings, Inference.";
pub const INFERENCE_SERVER_UNAVAILABLE: &str = "Inference server unavailable";
pub const RUNS_LOCAL_MODELS: &str = "Runs local models";
pub const RUNS_LOCAL_MODELS_DESCRIPTION: &str = "Every model this instance can select runs on hardware you control. Local instances come first and handle background writing such as titles and commit messages.";
pub const SETUP: &str = "Setup";
pub const RUNTIME: &str = "Runtime";
pub const DRIVER: &str = "Driver";
pub const ENVIRONMENT: &str = "Environment";
pub const MODELS: &str = "Models";
pub const CURSOR_ACCOUNT: &str = "Cursor account";
pub const CURSOR_ACCOUNT_DESCRIPTION: &str =
    "Using CURSOR_API_KEY. Remove it from this provider's environment to use browser sign-in.";
pub const CONTINUE_AUTHENTICATION: &str = "Continue authentication";
pub const REQUEST_EXPIRED: &str = "Authentication request expired";
pub const REQUEST_EXPIRED_DETAIL: &str =
    "Refresh the provider and start the authentication flow again.";
pub const CONTINUE_FAILED: &str = "Could not continue authentication";
/// The web app's `SecretSourceInput` says this inside the field.
pub const SAVED_SECRET: &str = "Saved. Enter a new value to replace it.";

pub const VARIABLES: &str = "Variables";
pub const VARIABLES_DESCRIPTION: &str = "API keys, base URLs, and other per-instance CLI settings.";
pub const ADD_VARIABLE: &str = "Add variable";
pub const VARIABLE_NAME: &str = "VARIABLE_NAME";
pub const VALUE: &str = "value";
pub const SENSITIVE_HINT: &str =
    "Sensitive values are stored separately and never returned to the app.";
pub const SENSITIVE: &str = "Sensitive, stored separately";
pub const PLAIN_TEXT: &str = "Plain text";

pub const REMOVAL_CONSEQUENCE: &str =
    "Its saved settings, including any custom binary path, will be removed.";
pub const ALSO_TURNED_OFF: &str = "It will also be turned off.";
pub const RESET: &str = "Reset";
pub const UPDATE_FAILED: &str = "Could not update provider instance";
pub const DELETE_FAILED: &str = "Could not delete provider instance";
pub const RESET_FAILED: &str = "Could not reset provider instance";
pub const FILES_REMAIN: &str = "Provider deleted, but managed files remain";
pub const REFRESH_FAILED: &str = "Failed to refresh providers";
pub const SETTINGS_FAILED: &str = "The settings update failed.";
pub const COMPACT_WINDOW_ERROR: &str =
    "Compact after 100,000 to 1,000,000 tokens. Leave empty to use Claude's default.";

pub const MODELS_DESCRIPTION: &str = "Model preferences and custom models are saved on the selected environment and shared across connected devices.";
pub const FILTER_MODELS: &str = "Filter models";
pub const ENABLE_ALL: &str = "Enable all";
pub const DISABLE_ALL: &str = "Disable all";
pub const ADD_CUSTOM_MODEL: &str = "Add custom model";
pub const NO_MODELS: &str = "No models reported for this provider yet.";
pub const NO_MODELS_MATCH: &str = "No models match.";
pub const FAVORITES: &str = "Favorites";
pub const ALL_MODELS: &str = "All";
pub const HIDDEN_FROM_PICKER: &str = "Hidden from picker";
pub const SHOWN_IN_PICKER: &str = "Shown in picker";
pub const CUSTOM_ALWAYS_SHOWN: &str = "Custom models are always shown in the picker";
pub const ADD: &str = "Add";
pub const CUSTOM: &str = "custom";
pub const ADD_FAVORITE: &str = "Add to favorites";
pub const REMOVE_FAVORITE: &str = "Remove from favorites";
pub const MOVE_UP: &str = "Move up";
pub const MOVE_DOWN: &str = "Move down";
pub const REMOVE_CUSTOM_MODEL: &str = "Remove custom model";
pub const FAST_MODE: &str = "Fast mode";
pub const NO_REASONING: &str = "No reasoning";
pub const ENTER_SLUG: &str = "Enter a model slug.";
pub const MODEL_BUILT_IN: &str = "That model is already built in.";
pub const MODEL_SAVED: &str = "That custom model is already saved.";
pub const MODEL_PREFERENCES_FAILED: &str = "Model preferences not saved";

pub const ACCOUNT: &str = "Account";
pub const PROVIDER_DEFAULT: &str = "Provider default";
pub const SIGN_IN_METHOD: &str = "Sign-in method";
pub const STARTING_SIGN_IN: &str = "Starting sign-in…";
pub const CONNECTING: &str = "Connecting…";
pub const CHECKING_CREDENTIALS: &str = "Checking credentials and loading models…";
pub const CHECKING_ACCOUNT: &str = "Checking your account…";
pub const FINISH_IN_TERMINAL: &str = "Complete sign-in in the terminal below.";
pub const ENTER_CREDENTIALS: &str = "Enter your credentials below.";
pub const FINISH_IN_BROWSER: &str = "Finish signing in in your browser.";
pub const SIGNED_IN: &str = "Signed in.";
pub const DISCOVERING: &str = "Discovering sign-in methods…";
pub const EXTERNAL_SETUP: &str =
    "No in-app sign-in advertised. Follow the provider's docs to finish setup.";
pub const OPEN_BROWSER: &str = "Open browser";
pub const COPY_SIGN_IN_LINK: &str = "Copy sign-in link";
pub const NOT_A_WEB_ADDRESS: &str = "This sign-in link is not a web address, so it was not opened.";
pub const OPEN_DOCS: &str = "Open docs";
pub const CANCEL_SIGN_IN: &str = "Cancel sign-in";
pub const CHANGE_ACCOUNT: &str = "Change account";
pub const RETRY_CONNECTION: &str = "Retry connection";
pub const RETRY_SIGN_IN: &str = "Retry sign-in";
pub const CONNECT: &str = "Connect";
pub const SIGN_IN: &str = "Sign in";
pub const SIGN_OUT: &str = "Sign out";
pub const CONTINUE: &str = "Continue";
pub const PASTE_CALLBACK: &str =
    "If the final localhost page does not load, paste its full URL here.";

pub const USAGE_PROVIDERS: &str = "Usage providers";
pub const ADD_HUB: &str = "Add hub";
pub const ADD_HTTP_SOURCE: &str = "Add HTTP source";
pub const NO_USAGE_SOURCES: &str = "No usage sources configured.";
pub const HTTP_QUOTA_SOURCE: &str = "HTTP quota source";
pub const CLI_PROXY: &str = "CLIProxyAPI";
pub const SOURCE_REMOVAL: &str =
    "The saved connection and its credentials are removed from this environment.";
pub const ADD_HTTP_TITLE: &str = "Add an HTTP quota source";
pub const ADD_HUB_TITLE: &str = "Add a CLIProxyAPI hub";
pub const ENDPOINT_URL: &str = "Endpoint URL";
pub const HUB_URL: &str = "Hub URL";
pub const URL_PLACEHOLDER: &str = "https://hub.example.ts.net:8318";
pub const BEARER_TOKEN: &str = "Bearer token (optional)";
pub const MANAGEMENT_KEY: &str = "Management key";
pub const LABEL_OPTIONAL: &str = "Label (optional)";
pub const LABEL_DEFAULT: &str = "Defaults to the hub's host name";
pub const ADD_SOURCE: &str = "Add source";

pub const ADVANCED: &str = "Advanced";
pub const HEALTH_INTERVAL: &str = "Health check interval";
pub const HEALTH_INTERVAL_DESCRIPTION: &str =
    "Refresh provider status, versions, and models in the background. Set to 0 to disable.";
pub const RESET_HEALTH_INTERVAL: &str = "Reset provider health check interval to default";
pub const HEALTH_INTERVAL_INPUT: &str = "Provider health check interval in seconds";
pub const SECONDS: &str = "seconds";
pub const COMPACT_IDLE: &str = "Compact idle threads";
pub const COMPACT_IDLE_DESCRIPTION: &str = "When to compact an idle Claude thread over 200,000 tokens: after you return, just before its prompt cache expires, or never. Each Claude provider can override this.";
pub const RESET_COMPACT_IDLE: &str = "Reset compact idle threads to default";

pub const PROVIDER: &str = "Provider";
pub const IDENTITY: &str = "Identity";
pub const CONFIG: &str = "Config";
pub const SHOW_MORE: &str = "Show more";
pub const SHOW_LESS: &str = "Show less";
pub const FROM_REGISTRY: &str = "Or choose from ACP Registry";
pub const SEARCH_REGISTRY: &str = "Search ACP Registry";
pub const SEARCH_AGENTS: &str = "Search agents…";
pub const SEARCH: &str = "Search";
pub const SEARCHING: &str = "Searching the registry...";
pub const NO_AGENTS: &str = "No compatible agents found";
pub const BROADER_SEARCH: &str = "Try a broader search.";
pub const ENTER_MANUALLY: &str = "Enter manually";
pub const LOCAL_COMMAND: &str = "Local ACP command";
pub const LOCAL_ACP: &str = "Local ACP";
pub const ADDED: &str = "Added";
pub const PREPARING: &str = "Preparing";
pub const DOWNLOADING: &str = "Downloading";
pub const SELECT_ACP: &str = "Select an ACP or configure one manually.";
pub const EXECUTABLE_REQUIRED: &str = "Executable is required.";
pub const LABEL: &str = "Label";
pub const LABEL_DESCRIPTION: &str = "Shown in the provider list.";
pub const LABEL_PLACEHOLDER: &str = "e.g. Work";
pub const INSTANCE_ID: &str = "Instance ID";
pub const INSTANCE_ID_DESCRIPTION: &str = "Letters, digits, '-', or '_'.";
pub const ID_REQUIRED: &str = "Instance ID is required.";
pub const ID_TOO_LONG: &str = "Instance ID must be 64 characters or fewer.";
pub const ID_LETTERS: &str =
    "Instance ID must start with a letter and use only letters, digits, '-', or '_'.";
pub const NO_CONFIG: &str =
    "This driver has no required configuration. You can add the instance now.";
pub const BACK: &str = "Back";
pub const NEXT: &str = "Next";
pub const ADDING: &str = "Adding...";
pub const ADD_INSTANCE: &str = "Add instance";
pub const ADD_FAILED: &str = "Could not add provider instance";
pub const ADDED_TITLE: &str = "Provider instance added";
pub const HEX_COLOR: &str = "Custom hex accent color";
pub const USE_A_HEX_COLOR: &str = "Use a color of six hex digits.";
pub const VARIABLE_NAME_ERROR: &str = "Use letters, digits and '_', and do not start with a digit.";
pub const VARIABLE_TAKEN: &str = "This instance already has a variable of this name.";

pub const NOT_SAVED: &str = "Could not save the settings";
pub const DETECTED: &str = "Detected on this machine";
pub const RESCAN: &str = "Rescan";
pub const LOOKING: &str = "Looking for agent harnesses…";
pub const NOTHING_DETECTED: &str =
    "No agent CLIs or VS Code extensions were found on this machine. Install one, then rescan.";
pub const SCANNED: &str = "Scanned PATH, npm, bun and scoop folders, VS Code-family extension folders, desktop apps, and config folders.";
pub const ENABLE: &str = "Enable";
pub const ENABLED: &str = "Enabled";
pub const CONNECT_ACP: &str = "Connect ACP";
pub const CONNECTED: &str = "Connected";
pub const NO_ADAPTER: &str = "No adapter yet";
pub const CHOOSE_EXECUTABLE: &str = "Choose executable…";
pub const HIDE: &str = "Hide";
pub const HIDE_HIDDEN: &str = "Hide hidden harnesses";
pub const UPDATE_PATH: &str = "Update path";
pub const DISABLE: &str = "Disable";
pub const SAVE: &str = "Save";
pub const SAVED_PROGRAM_MOVED: &str = "Saved program not found here";
pub const NOT_FOUND_HERE: &str = "Not found on this machine";
pub const ONLY_SETTINGS_FOUND: &str = "Only its settings folder was found; the program itself was not. Install it, or choose its executable.";
pub const EXECUTABLE_PLACEHOLDER: &str =
    "Full path, e.g. C:\\Users\\you\\AppData\\Roaming\\npm\\opencode.cmd";

pub const TEXT_GENERATORS: &str = "Text generators";
pub const ADD_GENERATOR: &str = "Add generator";
pub const NO_GENERATORS: &str = "No text generators yet";
pub const NO_GENERATORS_DESCRIPTION: &str = "Add a model API to write thread titles, commit messages, and other short text without starting a coding agent.";
pub const EDIT: &str = "Edit";
pub const SHOW_MODELS: &str = "Show models";
pub const SERVICE: &str = "Service";
pub const BASE_URL: &str = "Base URL";
pub const API_KEY: &str = "API key";
pub const API_KEY_OPTIONAL: &str = "API key (optional)";
pub const NAME_OPTIONAL: &str = "Name (optional)";
pub const ADD_GENERATOR_TITLE: &str = "Add a text generator";
pub const GENERATOR_DIALOG_DESCRIPTION: &str = "Writes thread titles, commit messages, and other short text without starting a coding agent. Your API key is stored on this environment.";
pub const CONNECTING_GENERATOR: &str = "Connecting";
pub const SAVE_AND_CONTINUE: &str = "Save and continue";
pub const DONE: &str = "Done";
pub const TEST: &str = "Test";
pub const FOLLOWS_TEXT_MODEL: &str = "Follows the text generation model";
pub const LOADING_MODELS: &str = "Loading the model list.";
pub const MODELS_FAILED: &str = "The model list couldn't load.";
pub const REFRESH_MODELS: &str = "Refresh";

pub const REMOVE_RUNTIME: &str = "Remove downloaded runtime";
pub const REMOVE_RUNTIME_TITLE: &str = "Remove runtime?";
pub const CANCEL_INSTALLATION: &str = "Cancel installation";
pub const UPDATE_ANTIGRAVITY: &str = "Update Antigravity";
pub const REINSTALL_ANTIGRAVITY: &str = "Reinstall Antigravity";
pub const RETRY_INSTALLATION: &str = "Retry installation";
pub const INSTALL_MANAGED: &str = "Install managed runtime";
pub const INSTALL_ANTIGRAVITY: &str = "Install Antigravity";
pub const CHATGPT_ACCOUNT: &str = "ChatGPT account";
pub const PREPARING_SIGN_IN: &str = "Preparing sign-in.";
pub const OPEN_SIGN_IN_PAGE: &str = "Open sign-in page";
pub const SIGNING_IN: &str = "Signing in...";
pub const UPDATE_CODEX: &str = "Update Codex";
pub const DISCONNECT: &str = "Disconnect";
pub const SETTING_UP: &str = "Setting up...";
pub const RECONNECT_ACCOUNT: &str = "Reconnect account";
pub const CONTINUE_WITH_CHATGPT: &str = "Continue with ChatGPT";
pub const DIFFERENT_ACCOUNT: &str = "Use a different account";
pub const USE_EXISTING_CLI: &str = "Use existing CLI";
pub const PASTE_FINAL_URL: &str =
    "If sign-in doesn't return to Ortres, paste the URL from the final localhost page.";
pub const REMOVE_CONNECTION: &str = "Remove connection";
pub const RECONNECT_CHATGPT: &str = "Reconnect ChatGPT";
pub const RECONNECT_DESCRIPTION: &str = "On OpenAI, sign in with the account you choose here.";

pub const APPLYING_SETTINGS_FOR: &str = "Applying settings for";
pub const ALL_PROJECTS: &str = "All projects";
pub const ON: &str = "on";
pub const OVERRIDDEN: &str = "Overridden for this project";
pub const OVERRIDDEN_WHERE: &str = "Overridden for this project. Show where this value comes from";
pub const RESET_TO_DEVICE: &str = "Reset to the device setting";
pub const LAYER_PROJECT: &str = "Project";
pub const LAYER_DEVICE: &str = "Device";
pub const STATE_ON: &str = "On";
pub const STATE_OFF: &str = "Off";
pub const KEY_VALUE: &str = "Value";
pub const KEY_SOURCE: &str = "API key source";
pub const SEARCH_MODELS: &str = "Search models";
