//! Copy for Welcome, copied verbatim from `WelcomePage.tsx`, `FirstRunGate.tsx`,
//! `projectImport.logic.ts`, `providerReadiness.logic.ts`, `welcomePage.logic.ts` and
//! `firstRun.logic.ts`.

pub const WELCOME_TO_ORTES: &str = "Welcome to Ortres";
pub const SETTING_UP: &str = "Setting up {label}.";
pub const THIS_COMPUTER: &str = "this computer";
pub const WELCOME: &str = "Welcome";
pub const AGENTS: &str = "Agents";
pub const PROJECTS: &str = "Projects";
pub const PHONE: &str = "Phone";
pub const CHECKING_LABEL: &str = "Checking {label}…";
pub const CHECKING: &str = "Checking…";
pub const SET_UP_ONE_AGENT: &str = "Set up one agent to start.";
pub const START_WITHOUT_AGENT: &str = "Start without an agent";
pub const START: &str = "Start";
pub const STARTING: &str = "Starting…";
pub const IMPORTING: &str = "Importing…";
pub const IMPORT_THREADS_AND_START: &str = "Import threads and start";
pub const ADD_MORE_AGENTS: &str = "Add more agents";
pub const SET_UP_AN_AGENT: &str = "Set up an agent";
pub const TURN_ON: &str = "Turn on";
pub const SET_UP: &str = "Set up";
pub const SIGN_IN: &str = "Sign in";
pub const DETAILS: &str = "Details";
pub const UPDATE: &str = "Update";
pub const INSTALL: &str = "Install";
pub const INSTALL_AGENT: &str = "Install {agent}";
pub const NOT_INSTALLED: &str = "Not installed";
pub const SIGN_IN_AGENT: &str = "Sign in: {agent}";
pub const SET_UP_AGENT: &str = "Set up: {agent}";
pub const TURN_ON_AGENT: &str = "Turn on: {agent}";
pub const ACTION_AGENT: &str = "{action}: {agent}";
pub const COULD_NOT_TURN_ON: &str = "Could not turn on {agent}";
pub const COULD_NOT_OPEN_TERMINAL: &str = "Could not open the setup terminal.";
pub const CANNOT_CONTROL_TERMINALS: &str = "This connection cannot control terminals.";
pub const CANNOT_MANAGE_AGENTS: &str = "This connection cannot manage agents.";
pub const MORE_AGENTS_ACP: &str = "More agents in the ACP Registry";
pub const BROWSE: &str = "Browse";
pub const USE_LOCAL_MODEL: &str = "Use a local model";
pub const RUN_MODELS: &str = "Run models on your own hardware. Cloud agents remain available.";
pub const CODE_TERMINAL_RUN: &str = "Run {command} in this terminal.";
pub const PREPARING_COMMAND: &str = "Preparing command...";
pub const REVIEW_COMMAND: &str = "Review the command, then press Enter to run it.";
pub const CHECKING_PROVIDER: &str = "Checking {agent}…";
pub const CLOSE: &str = "Close";
pub const COULD_NOT_SAVE_CODEX: &str = "Could not save Codex setup";

pub const HISTORY_IMPORT_OFF: &str = "Agent history import is off, so Ortres only manages threads created here. Turn it on in Settings, Maintenance to look at Claude Code, Codex, or Pi projects.";
pub const HISTORY_IMPORT_PROMPT: &str = "Ortres can read your Claude Code, Codex, and Pi history to offer projects and threads. Nothing is read until you choose to look.";
pub const SCAN_THIS_COMPUTER: &str = "Scan this computer";
pub const OPEN_SETTINGS: &str = "Open settings";
pub const LOOKING_FOR_PROJECTS: &str = "Looking for projects in your {sources} history…";
pub const FROM_HISTORY: &str = "From your {sources} history";
pub const IMPORT_PROJECTS: &str = "Import projects and their threads";
pub const IMPORT_COUNT_PROJECTS: &str = "Import {count} projects and their threads";
pub const IMPORT_ONE_PROJECT: &str = "Import {count} project and their threads";
pub const REVIEW_ALL: &str = "Review all {count}";
pub const HIDE: &str = "Hide";
pub const SELECT_ALL: &str = "Select all";
pub const SELECT_NONE: &str = "Select none";
pub const SELECTED_OF_TOTAL: &str = "{selected} of {total} selected";
pub const OTHER_FOLDERS: &str = "Other folders";
pub const COULD_NOT_CHECK_PROJECTS: &str = "Could not check projects. {error}";
pub const COULD_NOT_CHECK_AGAIN: &str = "Could not check projects again. {error}";
pub const RETRY: &str = "Retry";
pub const SCAN_LIMIT: &str = "Scan limit reached. Some projects or conversations may be missing.";
pub const IMPORT_PERMISSION: &str = "This connection cannot import projects or thread history.";
pub const IMPORT_HISTORY_FAILED: &str = "Could not import thread history.";
pub const IMPORTED_THREADS: &str = "Imported {count} threads.";
pub const IMPORTED_THREADS_SOME_MISSING: &str =
    "Imported {count} threads. Some thread history could not be imported.";
pub const THREADS_NOT_IMPORTED: &str = "{count} threads could not be imported.";
pub const SOME_HISTORY_NOT_IMPORTED: &str = "Some history was not imported";
pub const COULD_NOT_FINISH: &str = "Could not finish setup";
pub const SETTINGS_NOT_SAVED: &str = "Your settings could not be saved. Try again.";
pub const FINISHING_SETUP: &str = "Finishing setup";
pub const ONE_MOMENT: &str = "One moment.";
pub const IMPORT_PROJECT_AND_START: &str = "Import {count} project and start";
pub const IMPORT_PROJECTS_AND_START: &str = "Import {count} projects and start";

pub const USE_PHONE: &str = "Use Ortres on your phone";
pub const SCAN_PHONE: &str = "Scan with your phone to get the app.";
pub const PHONE_APP_TITLE: &str = "Ortres app for iPhone and Android";
pub const CHECKING_CONNECT: &str = "Checking Ortres Connect…";
pub const COULD_NOT_CHECK_CONNECT: &str = "Could not check Ortres Connect.";
pub const CHECK_ORTES_CONNECT: &str = "Check Ortres Connect";
pub const PHONE_REACHABLE: &str =
    "Your phone can reach this computer. Sign in to the app with the same account.";
pub const CONNECT_ON: &str =
    "Ortres Connect is on for this computer. Sign in to the app with the same account.";
pub const CONNECT_UNREACHABLE: &str =
    "Ortres Connect is on, but the app cannot reach this computer.";
pub const SIGNED_IN_SHARE: &str = "Signed in. Share this computer so the app can reach it.";
pub const SET_UP_CONNECT: &str = "Set up Ortres Connect";
pub const SIGN_IN_CONNECT: &str =
    "Sign in to Ortres Connect here, then in the app with the same account.";
pub const RETRY_SIGN_IN: &str = "Retry sign-in";
pub const SIGN_IN_TO_CONNECT: &str = "Sign in to Ortres Connect";

pub const COULD_NOT_READ_SETTINGS: &str = "Could not read settings";
pub const STILL_CONNECTING: &str = "Still connecting";
pub const SETTINGS_COULD_NOT_LOAD: &str = "Your saved settings could not be loaded.";
pub const CANNOT_CONFIRM_WORKSPACE: &str = "Ortres could not confirm this workspace.";
pub const RELOAD: &str = "Reload";

pub const QUOTE_CLAUDE_WINDOWS: &str = "irm https://claude.ai/install.ps1 | iex";
pub const QUOTE_CLAUDE_POSIX: &str = "curl -fsSL https://claude.ai/install.sh | bash";
pub const QUOTE_CODEX_WINDOWS: &str = "irm https://chatgpt.com/codex/install.ps1 | iex";
pub const QUOTE_CODEX_POSIX: &str = "curl -fsSL https://chatgpt.com/codex/install.sh | sh";
