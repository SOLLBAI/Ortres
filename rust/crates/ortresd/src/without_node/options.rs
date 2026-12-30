//! What `ortresd --without-node` is started with: the flags, the `ORTRES_*` variables and the
//! desktop app's bootstrap envelope, by the precedence of `resolveServerConfig`
//! (apps/server/src/cli/config.ts). What asks for a part that is not here is refused. The usual home
//! is never assumed, because the installed app may be using it.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use ortres_paths::expand_home_path;
use ortres_shared::host_process;
use ortres_shared::js_text::js_trim;
use ortres_shared::ortres_env::{EnvList, apply_ortres_env_aliases};
use reqwest::Url;
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tracing::level_filters::LevelFilter;

use super::{ARGUMENT, text};
use crate::forge::source_control_github::server_git_hub_credentials::Redacted;
use crate::forge::tailscale::tailscale::DEFAULT_TAILSCALE_SERVE_PORT;
use crate::net::resolve_local_origin;
use crate::resource_monitor::desktop_host_channel::host_descriptor::open_desktop_host;
use crate::sidecar::TlsFiles;

/// `DEFAULT_PORT` of config.ts.
pub const DEFAULT_PORT: u16 = 3773;
/// `readBootstrapEnvelope`.
const ENVELOPE_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_ENVELOPE_BYTES: u64 = 1024 * 1024;
const MIN_DEV_AUTH_TOKEN_LENGTH: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Web,
    Desktop,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Desktop => "desktop",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        [Self::Web, Self::Desktop]
            .into_iter()
            .find(|mode| mode.name() == text)
    }
}

/// The Vite dev server in front of this one, and who may sign in because of it.
#[derive(Debug, PartialEq, Eq)]
pub struct DevServer {
    /// As `URL.toString()` writes it.
    pub url: String,
    /// `ORTRES_DEV_AUTH_TOKEN`, only of a web server.
    pub auth_token: Option<Redacted>,
    /// `ORTRES_DEV_ALLOWED_ORIGINS`: more origins that may use a browser session.
    pub allowed_origins: Vec<String>,
}

/// What only the desktop app gives: the secrets its windows sign in with, and its host channel.
#[derive(Debug, PartialEq, Eq)]
pub struct DesktopBootstrap {
    pub token: Redacted,
    pub secret: Option<Redacted>,
    /// Proves to the app that this is the server it started.
    pub readiness: Option<Redacted>,
    pub host_fd: Option<i64>,
    pub host_control_fd: Option<i64>,
    /// The program that samples the processes.
    pub resource_monitor: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub mode: Mode,
    pub base_dir: PathBuf,
    pub cwd: PathBuf,
    /// As it was given; an empty one means every interface.
    pub host: Option<String>,
    pub private_network_only: bool,
    /// `None` takes [`DEFAULT_PORT`], or another one when that is in use.
    pub port: Option<u16>,
    pub static_dir: Option<PathBuf>,
    /// `None` for every server that is not for development.
    pub dev_server: Option<DevServer>,
    /// `None` without local mTLS; no files at all stand for the certificates of this home.
    pub mtls: Option<TlsFiles>,
    /// The port of Tailscale Serve, `None` while that is not asked for.
    pub tailscale_serve_port: Option<u16>,
    /// Makes a project and a thread for `cwd` where it has none.
    pub bootstraps_project: bool,
    /// Shows the pairing link in the browser of this machine.
    pub opens_browser: bool,
    /// Of the server log.
    pub log_level: LevelFilter,
    /// The launcher of the background service started it, and starts it again after it ended.
    pub is_supervised: bool,
    /// `startupPresentation === "headless"`, of `t3 serve` and so of the service: prints how other
    /// devices reach this server.
    pub is_headless: bool,
    /// Only from a bootstrap envelope.
    pub desktop_bootstrap: Option<DesktopBootstrap>,
}

impl Options {
    /// Whether the desktop app started this server: only that gives an envelope.
    pub fn is_of_desktop_app(&self) -> bool {
        self.mode == Mode::Desktop && self.desktop_bootstrap.is_some()
    }

    /// Whether this server only has to end to be started again. The desktop app does so too.
    pub fn starts_again(&self) -> bool {
        self.is_supervised || self.is_of_desktop_app()
    }

    /// Where a browser on this machine reaches this server.
    pub fn local_origin(&self, port: u16) -> String {
        let origin = resolve_local_origin(self.host.as_deref(), port);
        if self.mtls.is_some() {
            origin.replacen("http:", "https:", 1)
        } else {
            origin
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Takes {
    Text,
    Boolean,
}

/// Not a variable, which every program that the server runs would inherit.
pub const SUPERVISED: &str = "supervised";
/// What `t3 serve` adds.
pub const HEADLESS: &str = "headless";

const FLAGS: [(&str, Takes); 20] = [
    ("auto-bootstrap-project-from-cwd", Takes::Boolean),
    ("base-dir", Takes::Text),
    ("bootstrap-fd", Takes::Text),
    ("dev-url", Takes::Text),
    (HEADLESS, Takes::Boolean),
    ("host", Takes::Text),
    ("lan", Takes::Boolean),
    ("log-level", Takes::Text),
    // Each call is always in `ortresd-rpc.ndjson`.
    ("log-websocket-events", Takes::Boolean),
    ("mode", Takes::Text),
    ("mtls", Takes::Boolean),
    ("no-browser", Takes::Boolean),
    ("port", Takes::Text),
    ("static-dir", Takes::Text),
    (SUPERVISED, Takes::Boolean),
    ("tailscale-serve", Takes::Boolean),
    ("tailscale-serve-port", Takes::Text),
    ("tls-ca", Takes::Text),
    ("tls-cert", Takes::Text),
    ("tls-key", Takes::Text),
];

fn takes(name: &str) -> Option<Takes> {
    let flag = FLAGS.iter().find(|(flag, _)| *flag == name)?;
    Some(flag.1)
}

/// The flags and variables, before the envelope they may name is read. The variables can hold
/// secrets, so this has no `Debug`.
pub struct Given {
    flags: BTreeMap<String, String>,
    cwd: Option<String>,
    environment: EnvList,
}

impl Given {
    /// Splits the arguments as Effect's command line does.
    pub fn parse(
        args: impl IntoIterator<Item = String>,
        mut environment: EnvList,
    ) -> anyhow::Result<Self> {
        apply_ortres_env_aliases(&mut environment, &mut |warning| eprintln!("{warning}"));
        let mut flags = BTreeMap::new();
        let mut operands = Vec::new();
        let mut args = args.into_iter().peekable();
        while let Some(arg) = args.next() {
            if arg == "--" {
                operands.extend(args.by_ref());
                break;
            }
            if !is_option(&arg) {
                operands.push(arg);
                continue;
            }
            let long = arg
                .strip_prefix("--")
                .with_context(|| format!("{ARGUMENT} does not know {arg}"))?;
            let (name, inline) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (long, None),
            };
            let name = match name {
                "log-ws-events" => "log-websocket-events",
                name => name,
            };
            let (name, value) = if let Some(takes) = takes(name) {
                let value = match (inline, takes) {
                    (Some(value), _) => value,
                    (None, Takes::Text) => args
                        .next_if(|next| !is_option(next))
                        .with_context(|| format!("--{name} needs a value"))?,
                    (None, Takes::Boolean) => args
                        .next_if(|next| boolean(next).is_some())
                        .unwrap_or_else(|| "true".to_owned()),
                };
                (name, value)
            } else if let Some(name) = name
                .strip_prefix("no-")
                .filter(|name| takes(name) == Some(Takes::Boolean))
            {
                if inline.is_some() || args.peek().is_some_and(|next| boolean(next).is_some()) {
                    bail!("--no-{name} takes no value");
                }
                (name, "false".to_owned())
            } else {
                bail!("{ARGUMENT} does not know --{name}");
            };
            if flags.insert(name.to_owned(), value).is_some() {
                bail!("--{name} was given more than once");
            }
        }
        if operands.len() > 1 {
            bail!("{ARGUMENT} takes one working folder");
        }
        Ok(Self {
            flags,
            cwd: operands.pop(),
            environment,
        })
    }

    fn flag(&self, name: &str) -> Option<&str> {
        self.flags.get(name).map(String::as_str)
    }

    /// An empty variable is one that is not set.
    fn variable(&self, name: &str) -> Option<&str> {
        self.environment
            .iter()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| value.as_deref())
            .filter(|value| !value.is_empty())
    }

    /// What `read` makes of the flag, or else of the variable. Both have to be right.
    fn read<T>(
        &self,
        flag: &str,
        variable: &str,
        read: impl Fn(&str) -> Option<T>,
    ) -> anyhow::Result<Option<T>> {
        let one = |name: String, text: Option<&str>| {
            text.map(|text| read(text).with_context(|| format!("the value of {name} is not valid")))
                .transpose()
        };
        let by_flag = one(format!("--{flag}"), self.flag(flag))?;
        let by_variable = one(variable.to_owned(), self.variable(variable))?;
        Ok(by_flag.or(by_variable))
    }

    /// The token is read, and has to be right, only where it signs anybody in. An error never
    /// repeats it.
    fn dev_server(&self, mode: Mode) -> anyhow::Result<Option<DevServer>> {
        let url = |text: &str| Url::parse(text).ok().map(String::from);
        let Some(url) = self.read("dev-url", "VITE_DEV_SERVER_URL", url)? else {
            return Ok(None);
        };
        let token = self
            .variable("ORTRES_DEV_AUTH_TOKEN")
            .map(js_trim)
            .filter(|token| mode == Mode::Web && !token.is_empty());
        if token.is_some_and(|token| token.encode_utf16().count() < MIN_DEV_AUTH_TOKEN_LENGTH) {
            bail!(
                "ORTRES_DEV_AUTH_TOKEN must contain at least {MIN_DEV_AUTH_TOKEN_LENGTH} characters."
            );
        }
        let origins = self.variable("ORTRES_DEV_ALLOWED_ORIGINS");
        Ok(Some(DevServer {
            url,
            auth_token: token.map(|token| Redacted::make(token.to_owned())),
            allowed_origins: origins
                .unwrap_or_default()
                .split(',')
                .map(js_trim)
                .filter(|origin| !origin.is_empty())
                .map(str::to_owned)
                .collect(),
        }))
    }

    /// Has to run on a runtime.
    pub async fn read_envelope(&self) -> anyhow::Result<Option<String>> {
        let Some(fd) = self.read("bootstrap-fd", "ORTRES_BOOTSTRAP_FD", integer)? else {
            return Ok(None);
        };
        let descriptor = open_desktop_host(fd)
            .with_context(|| format!("could not open the bootstrap descriptor {fd}"))?;
        let mut line = String::new();
        let mut input = BufReader::new(descriptor.stream.take(MAX_ENVELOPE_BYTES));
        tokio::time::timeout(ENVELOPE_TIMEOUT, input.read_line(&mut line))
            .await
            .context("the bootstrap envelope did not arrive")?
            .context("could not read the bootstrap envelope")?;
        Ok(Some(line))
    }

    /// `here` is the working folder and `home` the user's, which `~` stands for.
    pub fn resolve(
        &self,
        envelope: Option<&str>,
        here: &Path,
        home: &str,
    ) -> anyhow::Result<Options> {
        // An end without a line is no envelope.
        let envelope = match envelope.filter(|envelope| !envelope.is_empty()) {
            Some(line) => Envelope::parse(line)?,
            None => Envelope::default(),
        };

        let mode = self
            .read("mode", "ORTRES_MODE", Mode::parse)?
            .or(envelope.mode)
            .unwrap_or(Mode::Web);
        let dev_server = self.dev_server(mode)?;
        let folder = |text: &str| resolve_path(here, &expand_home_path(text.trim(), home));
        // A blank flag hides the variable, as in Node.
        let base_dir = self
            .flag("base-dir")
            .or_else(|| self.variable("ORTRES_HOME"))
            .filter(|folder| !folder.trim().is_empty())
            .or(envelope.home.as_deref())
            .filter(|folder| !folder.trim().is_empty())
            .with_context(|| format!("{ARGUMENT} needs --base-dir"))?;
        let host = self
            .flag("host")
            .or_else(|| self.variable("ORTRES_HOST"))
            .map(str::to_owned)
            .or(envelope.host);
        let lan = self.read("lan", "ORTRES_LAN", boolean)?.unwrap_or(false);
        let private_network_only = host.is_none() && mode == Mode::Web && lan;
        let fallback = match mode {
            _ if private_network_only => Some("0.0.0.0"),
            Mode::Desktop => Some("127.0.0.1"),
            Mode::Web => None,
        };
        let port = self
            .read("port", "ORTRES_PORT", port_in)?
            .or(envelope.port)
            .or((mode == Mode::Desktop).then_some(DEFAULT_PORT));
        let static_dir = self.flag("static-dir").map(folder);
        let by_variable = self.read("", "ORTRES_LOG_LEVEL", level_of_variable)?;
        // Node's own level is Info. These are the lines that a fault is found with.
        let log_level = self
            .read("log-level", "", level_of_flag)?
            .or(by_variable)
            .unwrap_or(LevelFilter::WARN);
        // Only checked, as Node does.
        self.read("log-websocket-events", "ORTRES_LOG_WS_EVENTS", boolean)?;
        let file = |flag: &str, variable: &str| {
            self.flag(flag)
                .or_else(|| self.variable(variable))
                .filter(|path| !path.trim().is_empty())
                .map(|path| text(&folder(path)).map(str::to_owned))
                .transpose()
        };
        let files = TlsFiles {
            cert_path: file("tls-cert", "ORTRES_TLS_CERT")?,
            key_path: file("tls-key", "ORTRES_TLS_KEY")?,
            ca_path: file("tls-ca", "ORTRES_TLS_CA")?,
        };
        let mtls = self.read("mtls", "ORTRES_MTLS", boolean)? == Some(true)
            || files != TlsFiles::default();
        let tailscale_serve = self
            .read("tailscale-serve", "ORTRES_TAILSCALE_SERVE", boolean)?
            .unwrap_or(envelope.tailscale_serve);
        let serve_port = self
            .read(
                "tailscale-serve-port",
                "ORTRES_TAILSCALE_SERVE_PORT",
                port_in,
            )?
            .or(envelope.tailscale_serve_port)
            .unwrap_or(DEFAULT_TAILSCALE_SERVE_PORT);
        let bootstraps_project = self.read(
            "auto-bootstrap-project-from-cwd",
            "ORTRES_AUTO_BOOTSTRAP_PROJECT_FROM_CWD",
            boolean,
        )?;
        let no_browser = self.read("no-browser", "ORTRES_NO_BROWSER", boolean)?;
        let is_supervised = self.flag(SUPERVISED).and_then(boolean) == Some(true);
        // The launcher of the service runs what `t3 serve` runs.
        let is_headless = is_supervised || self.flag(HEADLESS).and_then(boolean) == Some(true);
        Ok(Options {
            mode,
            base_dir: folder(base_dir),
            cwd: folder(self.cwd.as_deref().unwrap_or_default()),
            host: host.or(fallback.map(str::to_owned)),
            private_network_only,
            port,
            static_dir: static_dir.or_else(installed_web_app),
            dev_server,
            mtls: mtls.then_some(files),
            tailscale_serve_port: tailscale_serve.then_some(serve_port),
            bootstraps_project: bootstraps_project.unwrap_or(false),
            opens_browser: no_browser == Some(false),
            log_level,
            is_supervised,
            is_headless,
            desktop_bootstrap: envelope.bootstrap,
        })
    }
}

/// Reads all of it. Has to run on a runtime.
pub async fn read(given: &Given) -> anyhow::Result<Options> {
    let envelope = given.read_envelope().await?;
    given.resolve(
        envelope.as_deref(),
        &std::env::current_dir()?,
        &host_process::home_directory(),
    )
}

/// `DesktopBackendBootstrap`.
#[derive(Default)]
struct Envelope {
    mode: Option<Mode>,
    port: Option<u16>,
    host: Option<String>,
    home: Option<String>,
    tailscale_serve: bool,
    tailscale_serve_port: Option<u16>,
    bootstrap: Option<DesktopBootstrap>,
}

impl Envelope {
    /// The errors name a field and never what is in it.
    fn parse(line: &str) -> anyhow::Result<Self> {
        let fields: Map<String, Value> = serde_json::from_str(line)
            .map_err(|_| anyhow::anyhow!("the bootstrap envelope is no JSON object"))?;
        let check = |name: &str, needed: bool, valid: fn(&Value) -> bool| match fields.get(name) {
            None if !needed => Ok(()),
            Some(value) if valid(value) => Ok(()),
            _ => Err(anyhow::anyhow!(
                "{name} of the bootstrap envelope is not valid"
            )),
        };
        check("mode", true, |mode| mode == "desktop")?;
        check("noBrowser", true, Value::is_boolean)?;
        check("port", true, |port| port_of(port).is_some())?;
        check("t3Home", false, Value::is_string)?;
        check("host", true, Value::is_string)?;
        check("desktopBootstrapToken", true, Value::is_string)?;
        check("desktopBootstrapSecret", false, Value::is_string)?;
        check("desktopReadinessSecret", false, Value::is_string)?;
        check("shellEnvironmentPrepared", false, Value::is_boolean)?;
        check("tailscaleServeEnabled", true, Value::is_boolean)?;
        check("tailscaleServePort", true, |port| port_of(port).is_some())?;
        check("desktopAppUpdate", false, Value::is_boolean)?;
        for descriptor in [
            "desktopHostFd",
            "desktopHostControlFd",
            "desktopBrowserFd",
            "desktopBrowserControlFd",
        ] {
            check(descriptor, false, |fd| whole(fd).is_some_and(|fd| fd > 0))?;
        }
        check("resourceMonitorPath", false, |path| {
            path.as_str().is_some_and(|path| !path.trim().is_empty())
        })?;
        let text = |name: &str| fields.get(name).and_then(Value::as_str).map(str::to_owned);
        Ok(Self {
            mode: Some(Mode::Desktop),
            port: fields.get("port").and_then(port_of),
            host: text("host"),
            home: text("t3Home"),
            tailscale_serve: fields["tailscaleServeEnabled"] == true,
            tailscale_serve_port: fields.get("tailscaleServePort").and_then(port_of),
            bootstrap: text("desktopBootstrapToken").map(|token| DesktopBootstrap {
                token: Redacted::make(token),
                secret: text("desktopBootstrapSecret").map(Redacted::make),
                readiness: text("desktopReadinessSecret").map(Redacted::make),
                host_fd: fields.get("desktopHostFd").and_then(whole),
                host_control_fd: fields.get("desktopHostControlFd").and_then(whole),
                resource_monitor: text("resourceMonitorPath"),
            }),
        })
    }
}

/// `80.0` is a whole number in JavaScript.
fn whole(value: &Value) -> Option<i64> {
    whole_number(value.as_f64()?)
}

fn whole_number(number: f64) -> Option<i64> {
    const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
    (number.fract() == 0.0 && number.abs() <= MAX_SAFE_INTEGER).then_some(number as i64)
}

fn port_of(value: &Value) -> Option<u16> {
    u16::try_from(whole(value)?).ok().filter(|port| *port > 0)
}

fn port_in(text: &str) -> Option<u16> {
    u16::try_from(integer(text)?).ok().filter(|port| *port > 0)
}

/// Effect's number in a string: decimal, with no space around it.
fn number(text: &str) -> Option<f64> {
    let mantissa = text.split(['e', 'E']).next()?;
    let digits = |byte: u8| byte.is_ascii_digit() || b"+-.eE".contains(&byte);
    (mantissa.ends_with(|last: char| last.is_ascii_digit()) && text.bytes().all(digits))
        .then(|| text.parse().ok())?
}

fn integer(text: &str) -> Option<i64> {
    whole_number(number(text)?)
}

fn boolean(text: &str) -> Option<bool> {
    match text {
        "true" | "yes" | "on" | "1" | "y" => Some(true),
        "false" | "no" | "off" | "0" | "n" => Some(false),
        _ => None,
    }
}

fn level_of_flag(text: &str) -> Option<LevelFilter> {
    Some(match text {
        "all" | "trace" => LevelFilter::TRACE,
        "debug" => LevelFilter::DEBUG,
        "info" => LevelFilter::INFO,
        "warn" | "warning" => LevelFilter::WARN,
        "error" => LevelFilter::ERROR,
        // Nothing here is worse than an error.
        "fatal" | "none" => LevelFilter::OFF,
        _ => return None,
    })
}

/// Node reads the variable in this one spelling and the flag in the other.
fn level_of_variable(text: &str) -> Option<LevelFilter> {
    let known = [
        "All", "Trace", "Debug", "Info", "Warn", "Error", "Fatal", "None",
    ];
    let name = known.contains(&text).then(|| text.to_ascii_lowercase())?;
    level_of_flag(&name)
}

/// `-3` is a value and `-` one too.
fn is_option(arg: &str) -> bool {
    arg.starts_with('-') && arg != "-" && number(arg).is_none()
}

/// `path.resolve`: absolute, with `.` and `..` taken out without reading links.
fn resolve_path(here: &Path, path: &str) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in here.join(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved
}

/// `resolveStaticDir`: the `client` folder beside the program.
fn installed_web_app() -> Option<PathBuf> {
    let client = std::env::current_exe().ok()?.parent()?.join("client");
    client.join("index.html").is_file().then_some(client)
}

#[cfg(test)]
#[path = "options_tests.rs"]
mod tests;
