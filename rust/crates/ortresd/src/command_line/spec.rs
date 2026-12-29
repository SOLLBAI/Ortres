//! The commands that are here, as `t3` names and describes them, and their help
//! (`CliOutput.defaultFormatter` of effect/cli).

use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Boolean,
    Integer,
    Text,
    Choice(&'static [&'static str]),
}

/// What a value has to be beyond its [`Kind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Any,
    Port,
    Url,
    HttpUrl,
    Duration,
    NonBlank,
}

#[derive(Debug, Clone, Copy)]
pub struct Flag {
    pub name: &'static str,
    pub alias: Option<&'static str>,
    pub kind: Kind,
    pub check: Check,
    pub repeats: bool,
    pub description: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct Argument {
    pub name: &'static str,
    pub required: bool,
    pub check: Check,
    pub description: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct Command {
    pub name: &'static str,
    pub description: &'static str,
    /// What the list of the command above says, where that is not the description.
    pub short: Option<&'static str>,
    pub flags: &'static [Flag],
    pub arguments: &'static [Argument],
    pub subcommands: &'static [Command],
    /// `Command.unlisted` where not: it runs, and no help names it.
    pub is_listed: bool,
    /// Whether a command with subcommands does something without one.
    pub runs_alone: bool,
    /// What each does, and the command.
    pub examples: &'static [(&'static str, &'static str)],
}

pub const fn flag(name: &'static str, kind: Kind, description: &'static str) -> Flag {
    Flag {
        name,
        alias: None,
        kind,
        check: Check::Any,
        repeats: false,
        description,
    }
}

pub const fn checked(
    name: &'static str,
    kind: Kind,
    check: Check,
    description: &'static str,
) -> Flag {
    Flag {
        check,
        ..flag(name, kind, description)
    }
}

pub const fn argument(name: &'static str, check: Check, description: &'static str) -> Argument {
    Argument {
        name,
        required: true,
        check,
        description,
    }
}

pub const fn command(
    name: &'static str,
    description: &'static str,
    flags: &'static [Flag],
    arguments: &'static [Argument],
) -> Command {
    Command {
        name,
        description,
        short: None,
        flags,
        arguments,
        subcommands: &[],
        is_listed: true,
        runs_alone: false,
        examples: &[],
    }
}

pub const fn group(
    name: &'static str,
    description: &'static str,
    subcommands: &'static [Command],
) -> Command {
    Command {
        subcommands,
        ..command(name, description, &[], &[])
    }
}

/// `AuthGrantScope`.
pub const SCOPES: Kind = Kind::Choice(&[
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "environment:maintain",
    "preview:operate",
    "diagnostics:read",
    "terminal:read",
    "terminal:operate",
    "filesystem:read",
    "filesystem:write",
    "source-control:write",
    "access:read",
    "access:write",
    "relay:read",
    "relay:write",
    "relay:configure",
]);

const COMPLETION_SHELLS: Kind = Kind::Choice(&["bash", "zsh", "fish", "powershell", "sh", "pwsh"]);
const LOG_LEVELS: Kind = Kind::Choice(&[
    "all", "trace", "debug", "info", "warn", "warning", "error", "fatal", "none",
]);

pub const BASE_DIR: Flag = flag(
    "base-dir",
    Kind::Text,
    "Explicit Ortres data directory; runtime state is stored under userdata (equivalent to ORTRES_HOME).",
);
pub const DEV_URL: Flag = checked(
    "dev-url",
    Kind::Text,
    Check::Url,
    "Dev web URL to proxy/redirect to (equivalent to VITE_DEV_SERVER_URL).",
);
pub const JSON: Flag = flag(
    "json",
    Kind::Boolean,
    "Emit JSON instead of human-readable output.",
);
pub const SCOPE: Flag = Flag {
    repeats: true,
    ..flag(
        "scope",
        SCOPES,
        "Authorization scope to grant. Repeat for multiple scopes; replaces the default set: orchestration:read, orchestration:operate, settings:write, providers:manage, environment:maintain, preview:operate, diagnostics:read, terminal:read, terminal:operate, source-control:write, filesystem:read, filesystem:write, relay:read, access:read, access:write, relay:write.",
    )
};
pub const TTL: Flag = checked(
    "ttl",
    Kind::Text,
    Check::Duration,
    "TTL, for example `5m`, `1h`, `30d`, or `15 minutes`.",
);
pub const LABEL: Flag = flag("label", Kind::Text, "Optional human-readable label.");

const MODE: Flag = flag(
    "mode",
    Kind::Choice(&["web", "desktop"]),
    "Runtime mode. `desktop` keeps loopback defaults unless overridden.",
);
const PORT: Flag = checked(
    "port",
    Kind::Integer,
    Check::Port,
    "Port for the HTTP/WebSocket server.",
);
const HOST: Flag = flag(
    "host",
    Kind::Text,
    "Host/interface to bind (for example 127.0.0.1, 0.0.0.0, or a Tailnet IP).",
);
pub const NO_BROWSER_NAME: &str = "no-browser";
const NO_BROWSER: Flag = flag(
    NO_BROWSER_NAME,
    Kind::Boolean,
    "Disable automatic browser opening.",
);
const BOOTSTRAP_FD: Flag = flag(
    "bootstrap-fd",
    Kind::Integer,
    "Read one-time bootstrap secrets from the given file descriptor.",
);
pub const AUTO_BOOTSTRAP: &str = "auto-bootstrap-project-from-cwd";
const LOG_WEBSOCKET_EVENTS: Flag = Flag {
    alias: Some("log-ws-events"),
    ..flag(
        "log-websocket-events",
        Kind::Boolean,
        "Emit server-side logs for outbound WebSocket push traffic (equivalent to ORTRES_LOG_WS_EVENTS).",
    )
};
const TAILSCALE_SERVE: Flag = flag(
    "tailscale-serve",
    Kind::Boolean,
    "Configure Tailscale Serve to expose this backend over HTTPS on the Tailnet.",
);
const TAILSCALE_SERVE_PORT: Flag = checked(
    "tailscale-serve-port",
    Kind::Integer,
    Check::Port,
    "HTTPS port for Tailscale Serve when --tailscale-serve is enabled.",
);
const LAN: Flag = flag(
    "lan",
    Kind::Boolean,
    "Accept connections from your local network and tailnet, not only this machine (equivalent to ORTRES_LAN).",
);
const MTLS: Flag = flag(
    "mtls",
    Kind::Boolean,
    "Serve over local TLS 1.3 mutual TLS (mTLS) with auto-generated local CA and client certificates (equivalent to ORTRES_MTLS).",
);
const TLS_CERT: Flag = flag(
    "tls-cert",
    Kind::Text,
    "Path to a PEM server certificate for local mTLS (equivalent to ORTRES_TLS_CERT).",
);
const TLS_KEY: Flag = flag(
    "tls-key",
    Kind::Text,
    "Path to a PEM server private key for local mTLS (equivalent to ORTRES_TLS_KEY).",
);
const TLS_CA: Flag = flag(
    "tls-ca",
    Kind::Text,
    "Path to a PEM client CA bundle for local mTLS (equivalent to ORTRES_TLS_CA).",
);
const CWD: Argument = Argument {
    required: false,
    ..argument(
        "cwd",
        Check::Any,
        "Working directory for provider sessions (defaults to the current directory).",
    )
};

const AUTO_BOOTSTRAP_PROJECT: Flag = flag(
    AUTO_BOOTSTRAP,
    Kind::Boolean,
    "Create a project for the current working directory on startup when missing.",
);

const SERVE: Command = Command {
    short: Some("Run Ortres in this terminal, with no browser."),
    ..command(
        "serve",
        "Run Ortres in this terminal without opening a browser, and print pairing details. The background service runs this. To set up access from your other devices, run `t3 up`.",
        &[
            MODE,
            PORT,
            HOST,
            BASE_DIR,
            DEV_URL,
            NO_BROWSER,
            BOOTSTRAP_FD,
            LOG_WEBSOCKET_EVENTS,
            TAILSCALE_SERVE,
            TAILSCALE_SERVE_PORT,
            LAN,
            MTLS,
            TLS_CERT,
            TLS_KEY,
            TLS_CA,
        ],
        &[CWD],
    )
};

const START: Command = Command {
    is_listed: false,
    ..command(
        "start",
        "Same as `t3`.",
        &[
            MODE,
            PORT,
            HOST,
            BASE_DIR,
            DEV_URL,
            NO_BROWSER,
            BOOTSTRAP_FD,
            AUTO_BOOTSTRAP_PROJECT,
            LOG_WEBSOCKET_EVENTS,
            TAILSCALE_SERVE,
            TAILSCALE_SERVE_PORT,
            LAN,
            MTLS,
            TLS_CERT,
            TLS_KEY,
            TLS_CA,
        ],
        &[CWD],
    )
};

const PAIR_TTL: Flag = checked(
    "ttl",
    Kind::Text,
    Check::Duration,
    "Token TTL, for example `5m`, `1h`, or `15 minutes`. Defaults to 5 minutes.",
);
const PAIR_LABEL: Flag = flag(
    "label",
    Kind::Text,
    "Optional label shown in the server's connections list.",
);
const PAIR_TAILSCALE: Flag = flag(
    "tailscale",
    Kind::Boolean,
    "Publish the server over Tailscale Serve HTTPS and pair through the tailnet URL.",
);
const PAIR_TAILSCALE_PORT: Flag = checked(
    "tailscale-serve-port",
    Kind::Integer,
    Check::Port,
    "HTTPS port for Tailscale Serve when --tailscale is enabled.",
);
const PAIR: Command = command(
    "pair",
    "Mint a pairing token for a running Ortres server and print it as a QR code.",
    &[
        BASE_DIR,
        SCOPE,
        PAIR_TTL,
        PAIR_LABEL,
        PAIR_TAILSCALE,
        PAIR_TAILSCALE_PORT,
    ],
    &[],
);

const BASE_URL: Flag = checked(
    "base-url",
    Kind::Text,
    Check::HttpUrl,
    "Optional public base URL used to print a ready `/pair#token=...` link.",
);
const PAIRING_ID: Argument = argument("id", Check::NonBlank, "Pairing credential id to revoke.");
const PAIRING_CREATE: Command = command(
    "create",
    "Issue a new client pairing token.",
    &[BASE_DIR, DEV_URL, SCOPE, TTL, LABEL, BASE_URL, JSON],
    &[],
);
const PAIRING_LIST: Command = command(
    "list",
    "List active client pairing tokens without revealing their secrets.",
    &[BASE_DIR, DEV_URL, JSON],
    &[],
);
const PAIRING_REVOKE: Command = command(
    "revoke",
    "Revoke an active client pairing token.",
    &[BASE_DIR, DEV_URL],
    &[PAIRING_ID],
);
const PAIRING: Command = group(
    "pairing",
    "Manage one-time client pairing tokens.",
    &[PAIRING_CREATE, PAIRING_LIST, PAIRING_REVOKE],
);

const SUBJECT: Flag = flag("subject", Kind::Text, "Optional session subject.");
const TOKEN_ONLY: Flag = flag(
    "token-only",
    Kind::Boolean,
    "Print only the issued bearer token.",
);
const SESSION_ID: Argument = argument("session-id", Check::NonBlank, "Session id to revoke.");
const SESSION_ISSUE: Command = command(
    "issue",
    "Issue a scoped bearer access token for headless or remote clients.",
    &[
        BASE_DIR, DEV_URL, SCOPE, TTL, LABEL, SUBJECT, TOKEN_ONLY, JSON,
    ],
    &[],
);
const SESSION_LIST: Command = command(
    "list",
    "List active sessions without revealing bearer tokens.",
    &[BASE_DIR, DEV_URL, JSON],
    &[],
);
const SESSION_REVOKE: Command = command(
    "revoke",
    "Revoke an active session. An Ortres Connect device's session takes the device's trust and other sessions with it; if approval for new devices is off, the device can connect again on its own.",
    &[BASE_DIR, DEV_URL],
    &[SESSION_ID],
);
const SESSION: Command = group(
    "session",
    "Manage bearer sessions.",
    &[SESSION_ISSUE, SESSION_LIST, SESSION_REVOKE],
);

const DEVICE_CODE: Argument = argument(
    "code",
    Check::Any,
    "The code the device shows, such as `K7QM-2XFD`.",
);
const CONNECT_DEVICE_LIST: Command = command(
    "list",
    "List Ortres Connect devices waiting for approval and those already trusted.",
    &[BASE_DIR, DEV_URL, JSON],
    &[],
);
const CONNECT_DEVICE_APPROVE: Command = command(
    "approve",
    "Approve the waiting Ortres Connect device that shows this code.",
    &[BASE_DIR, DEV_URL],
    &[DEVICE_CODE],
);
const CONNECT_DEVICE_REVOKE: Command = command(
    "revoke",
    "Stop trusting an Ortres Connect device and end its sessions.",
    &[BASE_DIR, DEV_URL],
    &[DEVICE_CODE],
);
const CONNECT_DEVICE: Command = group(
    "connect-device",
    "Approve and revoke devices that reach this host through Ortres Connect.",
    &[
        CONNECT_DEVICE_LIST,
        CONNECT_DEVICE_APPROVE,
        CONNECT_DEVICE_REVOKE,
    ],
);

const SAN: Flag = flag(
    "san",
    Kind::Text,
    "Additional DNS hostname or IP address to include in the server certificate SAN list (repeatable).",
);
const REGENERATE: Flag = flag(
    "force",
    Kind::Boolean,
    "Regenerate the local CA and server certificate even if they already exist.",
);
const CERTIFICATE_LABEL: Flag = flag(
    "label",
    Kind::Text,
    "Human-readable name for the client certificate (e.g. `laptop`, `phone`).",
);
const CERTIFICATE_TTL: Flag = checked(
    "ttl",
    Kind::Text,
    Check::Duration,
    "Certificate validity duration, for example `30d`, `90d`, or `365d`.",
);
const OUT_DIR: Flag = flag(
    "out-dir",
    Kind::Text,
    "Optional directory to write the client cert, private key, and CA cert bundle into.",
);
const CERTIFICATE: Argument = argument(
    "id-or-fingerprint",
    Check::Any,
    "Client certificate id, serial number, or SHA-256 fingerprint.",
);
const MTLS_INIT: Command = command(
    "init",
    "Initialize (or inspect) the local mTLS CA and server certificate.",
    &[BASE_DIR, DEV_URL, SAN, REGENERATE, JSON],
    &[],
);
const MTLS_ISSUE: Command = command(
    "issue",
    "Issue a client certificate signed by the local mTLS CA.",
    &[
        BASE_DIR,
        DEV_URL,
        CERTIFICATE_LABEL,
        CERTIFICATE_TTL,
        OUT_DIR,
        JSON,
    ],
    &[],
);
const MTLS_LIST: Command = command(
    "list",
    "List issued local mTLS client certificates.",
    &[BASE_DIR, DEV_URL, JSON],
    &[],
);
const MTLS_REVOKE: Command = command(
    "revoke",
    "Revoke an issued local mTLS client certificate.",
    &[BASE_DIR, DEV_URL],
    &[CERTIFICATE],
);
const MTLS_STATUS: Command = command(
    "status",
    "Show local mTLS CA, server certificate, and client counts.",
    &[BASE_DIR, DEV_URL, JSON],
    &[],
);
const MTLS_CERTIFICATES: Command = group(
    "mtls",
    "Manage local TLS 1.3 mutual-TLS (mTLS) certificates.",
    &[MTLS_INIT, MTLS_ISSUE, MTLS_LIST, MTLS_REVOKE, MTLS_STATUS],
);

const AUTH: Command = group(
    "auth",
    "Manage the local auth control plane for headless deployments.",
    &[PAIRING, SESSION, CONNECT_DEVICE, MTLS_CERTIFICATES],
);

const TITLE: Flag = flag("title", Kind::Text, "Optional project title.");
const TRACK: Flag = Flag {
    repeats: true,
    ..flag(
        "track",
        Kind::Text,
        "A folder outside the path that the project also works in. Repositories inside the path are found on their own. Repeat for more.",
    )
};
const FORCE: Flag = flag(
    "force",
    Kind::Boolean,
    "Delete the project and all of its threads.",
);
const ADDED_PATH: Argument = argument("path", Check::Any, "Workspace root to add as a project.");
const REMOVED_PROJECT: Argument = argument(
    "project",
    Check::Any,
    "Project id or workspace root to remove.",
);
const RENAMED_PROJECT: Argument = argument(
    "project",
    Check::Any,
    "Project id or workspace root to rename.",
);
const NEW_TITLE: Argument = argument("title", Check::Any, "New project title.");
const PROJECT_ADD: Command = command(
    "add",
    "Add a project.",
    &[BASE_DIR, TITLE, TRACK],
    &[ADDED_PATH],
);
const PROJECT_REMOVE: Command = command(
    "remove",
    "Remove a project.",
    &[BASE_DIR, FORCE],
    &[REMOVED_PROJECT],
);
const PROJECT_RENAME: Command = command(
    "rename",
    "Rename a project.",
    &[BASE_DIR],
    &[RENAMED_PROJECT, NEW_TITLE],
);
const PROJECT: Command = group(
    "project",
    "Manage projects.",
    &[PROJECT_ADD, PROJECT_REMOVE, PROJECT_RENAME],
);

const STATUS_JSON: Flag = flag(
    "json",
    Kind::Boolean,
    "Print the settings as JSON. Does not test connections.",
);
const STATUS: Command = Command {
    examples: &[
        ("Show the settings.", "t3 status"),
        ("Print them for scripts and agents.", "t3 status --json"),
    ],
    ..command(
        "status",
        "Show service setup and remote access settings.",
        &[BASE_DIR, STATUS_JSON],
        &[],
    )
};

const AGENT: Flag = flag(
    "agent",
    Kind::Choice(&["claude", "codex", "antigravity"]),
    "Agent CLI to use. Default: ask when multiple are installed.",
);
const MODEL: Flag = flag(
    "model",
    Kind::Text,
    "Model passed through to the agent CLI. Default: the agent's default.",
);
const TRIAGE: Command = command(
    "triage",
    "Investigate an Ortres problem on this machine with Claude Code, Codex, or Antigravity, and help file a good issue.",
    &[BASE_DIR, AGENT, MODEL],
    &[],
);

const BROWSER_SETUP: Command = command(
    "setup",
    "Set up this Linux host for T3's browser: allow Chrome's sandbox and install its libraries and fonts.",
    &[BASE_DIR],
    &[],
);
const BROWSER: Command = group(
    "browser",
    "Manage T3's headless browser on this host.",
    &[BROWSER_SETUP],
);

const ALLOW_DOWNGRADE: Flag = flag(
    "allow-downgrade",
    Kind::Boolean,
    "Allow replacing a newer installed service with this older CLI version.",
);
const SERVICE_INSTALL: Command = command(
    "install",
    "Install Ortres as a background service for this user. `t3 up` also chooses how your other devices reach it.",
    &[BASE_DIR, ALLOW_DOWNGRADE],
    &[],
);
const SERVICE_UPDATE: Command = Command {
    is_listed: false,
    ..command(
        "update",
        "Deprecated. Run `t3 update` to move to a newer release.",
        &[BASE_DIR, ALLOW_DOWNGRADE],
        &[],
    )
};
const SERVICE_RESTART: Command = command(
    "restart",
    "Restart the background service. Picks up a version installed by `t3 update` that was not restarted at the time.",
    &[BASE_DIR],
    &[],
);
const SERVICE_UNINSTALL: Command = command(
    "uninstall",
    "Stop and remove the Ortres background service.",
    &[BASE_DIR],
    &[],
);
const SERVICE_STATUS: Command = command(
    "status",
    "Show whether the Ortres background service is installed.",
    &[BASE_DIR],
    &[],
);
const SERVICE_STOP: Command = command(
    "stop",
    "Stop the background service without removing it.",
    &[BASE_DIR],
    &[],
);
const SERVICE_START: Command = command(
    "start",
    "Start the background service again.",
    &[BASE_DIR],
    &[],
);
const UNDO: Flag = flag(
    "undo",
    Kind::Boolean,
    "Remove the protection this command set up.",
);
const PROTECT_YES: Flag = flag(
    "yes",
    Kind::Boolean,
    "Answer yes to every question, including SSH and Tailscale.",
);
const SERVICE_PROTECT: Command = command(
    "protect",
    "Protect the Ortres server from agents under memory pressure (Linux with systemd). Asks for sudo.",
    &[BASE_DIR, UNDO, PROTECT_YES],
    &[],
);
/// `stop` and `start` are not in Node.
const SERVICE: Command = group(
    "service",
    "Manage the Ortres background service.",
    &[
        SERVICE_INSTALL,
        SERVICE_RESTART,
        SERVICE_UNINSTALL,
        SERVICE_STATUS,
        SERVICE_PROTECT,
        SERVICE_STOP,
        SERVICE_START,
        SERVICE_UPDATE,
    ],
);

const ALL: Flag = Flag {
    alias: Some("a"),
    ..flag(
        "all",
        Kind::Boolean,
        "Completely remove Ortres: also delete all user data, databases, settings, caches, preferences, and the desktop app.",
    )
};
const YES: Flag = Flag {
    alias: Some("y"),
    ..flag(
        "yes",
        Kind::Boolean,
        "Remove everything without asking. Required from a script, where there is no prompt.",
    )
};
const UNINSTALL: Command = command(
    "uninstall",
    "Remove Ortres from this machine: the background service, launchers, and downloaded versions. Pass --all to also remove user data, caches, preferences, and the desktop app.",
    &[BASE_DIR, ALL, YES],
    &[],
);

/// Alone it does what `start` does.
pub static ROOT: Command = Command {
    flags: START.flags,
    arguments: START.arguments,
    runs_alone: true,
    ..group(
        "t3",
        "Run Ortres in this terminal and open it in your browser. To use it from your other devices, run `t3 up`.",
        &[
            SERVE,
            START,
            PAIR,
            AUTH,
            PROJECT,
            STATUS,
            SERVICE,
            UNINSTALL,
            BROWSER,
            TRIAGE,
            super::install::COMMAND,
            super::ssh_helper::COMMAND,
            super::up::COMMAND,
            super::update::COMMAND,
            super::connect::COMMAND,
            super::environment::COMMAND,
            super::theme::COMMAND,
            super::thread::COMMAND,
            super::doctor::COMMAND,
            super::policy::COMMAND,
        ],
    )
};

/// Allowed anywhere.
pub static GLOBAL_FLAGS: [Flag; 5] = [
    Flag {
        alias: Some("h"),
        ..flag("help", Kind::Boolean, "Show help information")
    },
    Flag {
        alias: Some("v"),
        ..flag("version", Kind::Boolean, "Show version information")
    },
    flag("wizard", Kind::Boolean, "Start wizard mode for a command"),
    flag(
        "completions",
        COMPLETION_SHELLS,
        "Print shell completion script",
    ),
    flag("log-level", LOG_LEVELS, "Sets the minimum log level"),
];

impl Command {
    pub fn subcommand(&self, name: &str) -> Option<&'static Command> {
        self.subcommands.iter().find(|command| command.name == name)
    }
}

/// Two columns. The first is never wider than `cap` unless a name is.
fn table(rows: &[(String, String)], cap: Option<usize>) -> String {
    let widest = rows.iter().map(|(left, _)| left.len()).max().unwrap_or(0) + 4;
    let column = cap.map_or(widest, |cap| widest.min(cap));
    let lines = rows.iter().map(|(left, right)| {
        let width = column.max(left.len() + 1);
        format!("  {left:width$}{right}")
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn flag_row(flag: &Flag, shows_values: bool) -> (String, String) {
    let mut left = format!("--{}", flag.name);
    if let Some(alias) = flag.alias {
        let dashes = if alias.len() == 1 { "-" } else { "--" };
        let _ = write!(left, ", {dashes}{alias}");
    }
    let mut right = flag.description.to_owned();
    match flag.kind {
        Kind::Boolean => {}
        Kind::Integer => left.push_str(" integer"),
        Kind::Text => left.push_str(" string"),
        Kind::Choice(choices) => {
            if shows_values {
                let _ = write!(left, " <{}>", choices.join("|"));
            } else {
                left.push_str(" choice");
            }
            let _ = write!(right, " (choices: {})", choices.join(", "));
        }
    }
    (left, right)
}

/// `path` is every word of the command, `t3` first.
pub fn help(command: &Command, path: &[&str]) -> String {
    let mut usage = path.join(" ");
    if command.subcommands.is_empty() {
        usage.push_str(" [flags]");
    } else {
        usage.push_str(" <subcommand> [flags]");
    }
    for argument in command.arguments {
        let _ = if argument.required {
            write!(usage, " <{}>", argument.name)
        } else {
            write!(usage, " [<{}>]", argument.name)
        };
    }
    let mut sections = vec![
        format!("DESCRIPTION\n  {}", command.description),
        format!("USAGE\n  {usage}"),
    ];
    if !command.arguments.is_empty() {
        let rows = command.arguments.iter().map(|argument| {
            let suffix = if argument.required { "" } else { " (optional)" };
            (
                format!("{} string", argument.name),
                format!("{}{suffix}", argument.description),
            )
        });
        let rows: Vec<_> = rows.collect();
        sections.push(format!("ARGUMENTS\n{}", table(&rows, Some(25))));
    }
    if !command.flags.is_empty() {
        let rows: Vec<_> = command
            .flags
            .iter()
            .map(|flag| flag_row(flag, false))
            .collect();
        sections.push(format!("FLAGS\n{}", table(&rows, None)));
    }
    let rows: Vec<_> = GLOBAL_FLAGS
        .iter()
        .map(|flag| flag_row(flag, true))
        .collect();
    sections.push(format!("GLOBAL FLAGS\n{}", table(&rows, None)));
    if !command.subcommands.is_empty() {
        let rows = command.subcommands.iter();
        let rows: Vec<_> = rows
            .filter(|command| command.is_listed)
            .map(|command| {
                let description = command.short.unwrap_or(command.description);
                (command.name.to_owned(), description.to_owned())
            })
            .collect();
        sections.push(format!("SUBCOMMANDS\n{}", table(&rows, Some(20))));
    }
    if !command.examples.is_empty() {
        let examples = command.examples.iter();
        let examples: Vec<_> = examples
            .map(|(what, command)| format!("  # {what}\n  {command}"))
            .collect();
        sections.push(format!("EXAMPLES\n{}", examples.join("\n\n")));
    }
    sections.join("\n\n")
}
