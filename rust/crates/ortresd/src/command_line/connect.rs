//! Port of `apps/server/src/cli/connect.ts`: signs this machine in to Ortres Connect, and turns its
//! link on and off. `t3 connect` alone is `t3 up --connect`, in `up.rs`.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use jiff::Timestamp;
use ortres_shared::js_text::js_trim;
use ortres_shared::relay_client::{
    CLOUDFLARED_PATH_ENV_NAME, InstallServices, RelayClient, RelayClientEnvironment,
};
use reqwest::{Method, Url};
use serde_json::{Value, json};
use tokio::time::Instant;

use super::Failure;
use super::auth::json_text;
use super::connect_sign_in::{OpenBrowser, SignInService, listen};
use super::home::{Home, Host, refuse_managed_policy, version};
use super::parse::Invocation;
use super::running_server::{Failed, with_server};
use super::service::command;
use super::sign_in::SignIn;
use super::spec::{self, BASE_DIR, Command, Flag, Kind, flag};
use super::terminal::Terminal;
use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::cloud::cli_credential::{CliCredential, CliCredentialError};
use crate::cloud::config::{
    CLOUD_LINK_REVOKED, CLOUD_LINKED_USER_ID, PUBLISH_AGENT_ACTIVITY_SECRET,
    RELAY_ENVIRONMENT_CREDENTIAL_SECRET, RELAY_URL_SECRET,
    is_agent_activity_publishing_enabled_value,
};
use crate::cloud::connect_reachability::{Reachability, format_result};
use crate::cloud::link_state::{CLOUD_CLI_DESIRED_LINK_SECRET, DesiredLink, LinkState};
use crate::cloud::public_config::{HostedApps, PublicConfig};
use crate::cloud::relay_client_rpc;
use crate::cloud::relay_response::{RelayCall, call_relay};
use crate::environment::server_environment::make_identity;
use crate::external_launcher::build_file_manager_reveal_power_shell_source::live;
use crate::fetch_client::fetch_client;
use crate::forge::source_control_github::server_git_hub_rest::HttpClient;
use crate::server_runtime_state::{
    is_process_alive, read_live_server_runtime_state, read_persisted_server_runtime_state,
};
use crate::without_node::options::DEFAULT_PORT;

pub const HEADLESS: Flag = flag(
    "headless",
    Kind::Boolean,
    "Sign in with a URL and code on any device. Automatic without a terminal or over SSH.",
);
const PUBLISH_ONLY: Flag = flag(
    "publish-only",
    Kind::Boolean,
    "Link to publish agent activity only, with no managed tunnel. Reach this environment out of band (e.g. Tailscale).",
);
const DISABLE: Flag = flag(
    "disable",
    Kind::Boolean,
    "Stop publishing agent activity to your mobile clients.",
);
const LOGIN: Command = spec::command(
    "login",
    "Authorize the Ortres Connect CLI without enabling remote access.",
    &[BASE_DIR, HEADLESS],
    &[],
);
const LINK: Command = spec::command(
    "link",
    "Authorize this environment for Ortres Connect on next start.",
    &[BASE_DIR, HEADLESS, PUBLISH_ONLY],
    &[],
);
const PUBLISH: Command = spec::command(
    "publish",
    "Toggle publishing agent activity (push notifications and Live Activities) to your mobile clients.",
    &[BASE_DIR, DISABLE],
    &[],
);
const STATUS: Command = spec::command(
    "status",
    "Show Ortres Connect setup and check that other devices can reach this machine.",
    &[BASE_DIR, spec::JSON],
    &[],
);
const UNLINK: Command = spec::command(
    "unlink",
    "Disable Ortres Connect while retaining the stored authorization.",
    &[BASE_DIR],
    &[],
);
const LOGOUT: Command = spec::command(
    "logout",
    "Disable Ortres Connect and clear the stored CLI authorization.",
    &[BASE_DIR],
    &[],
);
pub const COMMAND: Command = Command {
    flags: &[BASE_DIR, HEADLESS],
    runs_alone: true,
    ..spec::group(
        "connect",
        "Set up Ortres Connect for this machine. Same as `t3 up --connect`.",
        &[LOGIN, LINK, PUBLISH, STATUS, UNLINK, LOGOUT],
    )
};

const UNAVAILABLE: &str = "Ortres Connect commands are unavailable: this build is missing Ortres Connect public configuration.";
const UNREADABLE_CREDENTIAL: &str = "Could not read the stored Ortres Connect CLI credential.";
/// The relay may be slow, and a person waits.
const RELAY_TIMEOUT: Duration = Duration::from_secs(30);
const UNLINK_TIMEOUT: Duration = Duration::from_secs(5);
/// One check asks the endpoint, the tunnel's edge, and Tailscale, each with its own timeout.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const REACHABLE_WAIT: Duration = Duration::from_secs(60);
const REACHABLE_RETRY: Duration = Duration::from_secs(5);

/// The cloudflared that a tunnel needs.
pub trait RelayTool: Send + Sync {
    /// As `cloud.getRelayClientStatus` answers.
    fn status(&self) -> BoxFuture<'_, Value>;
    /// Its version, once it is there.
    fn install<'a>(
        &'a self,
        report: &'a (dyn Fn(&'static str) + Send + Sync),
    ) -> BoxFuture<'a, Result<String, String>>;
}

struct Cloudflared {
    client: RelayClient,
    environment: RelayClientEnvironment,
}

impl Cloudflared {
    fn of_process(home: &Home, host: &Host) -> Self {
        let given = host.variable(CLOUDFLARED_PATH_ENV_NAME).map(js_trim);
        Self {
            client: relay_client_rpc::client(&home.base_dir),
            environment: RelayClientEnvironment {
                executable_override: given.filter(|path| !path.is_empty()).map(str::to_owned),
                path: std::env::var("PATH").ok(),
            },
        }
    }
}

impl RelayTool for Cloudflared {
    fn status(&self) -> BoxFuture<'_, Value> {
        relay_client_rpc::status(&self.client, &self.environment).boxed()
    }

    fn install<'a>(
        &'a self,
        report: &'a (dyn Fn(&'static str) + Send + Sync),
    ) -> BoxFuture<'a, Result<String, String>> {
        async move {
            let download = relay_client_rpc::download()
                .ok_or("This machine cannot download the relay client.")?;
            let services = InstallServices {
                download,
                process_is_alive: is_process_alive,
            };
            let installed = self.client.install(&self.environment, &services, report);
            match installed.await {
                Ok(installed) => Ok(installed.version),
                Err(error) => Err(error.message),
            }
        }
        .boxed()
    }
}

/// What reaches out of this process. In the tests all of it is made up.
pub struct Outside {
    pub config: PublicConfig,
    pub hosted_app: String,
    pub http: HttpClient,
    pub relay_tool: Arc<dyn RelayTool>,
    pub open_browser: OpenBrowser,
    /// Whether the browser of the person is on another machine.
    pub is_remote: bool,
}

impl Outside {
    pub fn of_process(home: &Home, host: &Host) -> Self {
        let is_set = |name: &str| host.variable(name).is_some();
        Self {
            config: PublicConfig::of_server(),
            hosted_app: HostedApps::of_server(&version()).app,
            http: fetch_client(),
            relay_tool: Arc::new(Cloudflared::of_process(home, host)),
            open_browser: Arc::new(|url: String| {
                async move { live().launch_browser(&url).await.is_ok() }.boxed()
            }),
            is_remote: is_set("SSH_CONNECTION") || is_set("SSH_TTY"),
        }
    }

    pub fn refuse_without_config(&self) -> Result<(), Failure> {
        if self.config.is_complete {
            Ok(())
        } else {
            Err(Failure(UNAVAILABLE.to_owned()))
        }
    }
}

/// How the server that runs took the end of its link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveUnlink {
    NotRunning,
    ServerGone,
    Done,
    Failed(String),
}

enum RelayUnlink {
    NotSignedIn,
    Revoked,
    NotLinked,
}

#[derive(Clone, Copy)]
pub struct LinkOptions {
    pub is_headless: bool,
    pub is_publish_only: bool,
    /// For `up`, where Ortres Connect was chosen already: the relay client is installed unasked.
    pub installs_quietly: bool,
}

/// Commands named by the disconnect output, for this run's home.
pub struct DisconnectHints {
    pub unlink: String,
    pub login: String,
}

/// Ortres Connect of one home.
pub struct Connect<'a> {
    home: &'a Home,
    outside: &'a Outside,
    pub link: LinkState,
    credential: Arc<CliCredential>,
}

fn now_ms() -> i64 {
    Timestamp::now().as_millisecond()
}

fn not_stored(error: SecretStoreError) -> Failure {
    Failure(error.to_string())
}

pub fn connected_as(identity: Option<&str>) -> String {
    let identity = identity.filter(|identity| !identity.is_empty());
    identity.map_or_else(String::new, |identity| format!(" as {identity}"))
}

fn progress_text(stage: &str) -> &str {
    match stage {
        "checking" => "Checking existing installation",
        "waiting_for_lock" => "Waiting for installation lock",
        "downloading" => "Downloading",
        "verifying" => "Verifying download",
        "installing" => "Installing",
        "validating" => "Validating executable",
        "activating" => "Activating installation",
        other => other,
    }
}

impl<'a> Connect<'a> {
    pub fn open(home: &'a Home, outside: &'a Outside) -> Result<Self, Failure> {
        let secrets = ServerSecretStore::open(home.secrets_dir()).map_err(not_stored)?;
        let secrets = Arc::new(secrets);
        let credential = CliCredential::new(
            Arc::clone(&secrets),
            outside.config.cli_oauth.clone(),
            outside.http.clone(),
            Arc::new(now_ms),
        );
        Ok(Self {
            home,
            outside,
            link: LinkState::new(secrets),
            credential: Arc::new(credential),
        })
    }

    /// `authorizeCli`: who is signed in now.
    async fn authorize(
        &self,
        is_headless: bool,
        terminal: &mut Terminal,
    ) -> Result<Option<String>, Failure> {
        let Some(oauth) = &self.outside.config.cli_oauth else {
            return Err(Failure(UNAVAILABLE.to_owned()));
        };
        match self.credential.signed_in().await {
            Ok(Some(signed_in)) => return Ok(signed_in.identity),
            Ok(None) => {}
            Err(_) => terminal.say("Ortres Connect sign-in expired. Sign in again."),
        }
        let service = SignInService {
            oauth,
            http: &self.outside.http,
        };
        // Without a terminal no answer can open a browser, so a code it is.
        let wants_code = is_headless || self.outside.is_remote || !terminal.is_interactive;
        let mut answer = None;
        if !wants_code {
            let (app, open) = (&self.outside.hosted_app, &self.outside.open_browser);
            let listener = listen().await?;
            answer = service.in_browser(app, listener, open, terminal).await?;
        }
        let answer = match answer {
            Some(answer) => answer,
            None => service.by_code(terminal).await?,
        };
        self.credential.accept_sign_in(&answer).await.map_err(|_| {
            let text = "Could not authorize the Ortres Connect CLI. The answer of the sign-in service could not be read or stored.";
            Failure(text.to_owned())
        })
    }

    /// `acquireRelayClientForLink`: whether the relay client is there.
    async fn acquire_relay_client(
        &self,
        is_quiet: bool,
        terminal: &mut Terminal,
    ) -> Result<bool, Failure> {
        let status = self.outside.relay_tool.status().await;
        let ready = |version: &str| format!("✓ Relay client ready · cloudflared {version}");
        let version = status["version"].as_str().unwrap_or_default();
        if status["status"] == "available" {
            if !is_quiet {
                terminal.say(&ready(version));
            }
            return Ok(true);
        }
        if status["status"] == "missing" && !is_quiet {
            let question = format!(
                "The T3 relay client is required for Ortres Connect. Download and install version {version}?"
            );
            if !terminal.confirm(&question, false).await {
                terminal.say("Ortres Connect setup cancelled. The relay client was not installed.");
                return Ok(false);
            }
        }
        let (send, mut stages) = tokio::sync::mpsc::unbounded_channel();
        let report = move |stage: &'static str| {
            let _ = send.send(stage);
        };
        let mut show = |stage: &str| {
            if !is_quiet {
                terminal.say(&format!("Relay client: {}...", progress_text(stage)));
            } else if stage == "downloading" {
                terminal.say("Installing the Ortres Connect relay client...");
            }
        };
        let mut installing = self.outside.relay_tool.install(&report);
        let installed = loop {
            tokio::select! {
                biased;
                Some(stage) = stages.recv() => show(stage),
                installed = &mut installing => break installed,
            }
        };
        while let Ok(stage) = stages.try_recv() {
            show(stage);
        }
        let version = installed.map_err(Failure)?;
        if !is_quiet {
            terminal.say(&ready(&version));
        }
        Ok(true)
    }

    /// `linkEnvironmentForConnect`: who is signed in, once the next start of the server links.
    /// `None` when the person said no.
    pub async fn link(
        &self,
        options: LinkOptions,
        terminal: &mut Terminal,
    ) -> Result<Option<Option<String>>, Failure> {
        if !options.is_publish_only {
            let is_quiet = options.installs_quietly;
            if !self.acquire_relay_client(is_quiet, terminal).await? {
                return Ok(None);
            }
        }
        let identity = self.authorize(options.is_headless, terminal).await?;
        let mode = if options.is_publish_only {
            DesiredLink::PublishOnly
        } else {
            DesiredLink::Managed
        };
        self.link.set_desired(mode).map_err(not_stored)?;
        if self.link.drop_revoked_link().map_err(not_stored)? {
            terminal.say("Replacing the link Ortres Connect revoked.");
        }
        if options.is_publish_only {
            let published = self.link.set(PUBLISH_AGENT_ACTIVITY_SECRET, "true");
            published.map_err(not_stored)?;
        }
        Ok(Some(identity))
    }

    async fn ask_server(&self, scope: &str, time: Duration, path: &str) -> Result<Value, Failed> {
        let sign_in = SignIn::open(self.home, DEFAULT_PORT).await?;
        with_server(self.home, &sign_in, &[scope], time, async |server| {
            server.send(Method::POST, path, None).await
        })
        .await
    }

    /// `runLiveCloudUnlink`.
    async fn unlink_server(&self) -> LiveUnlink {
        let state = read_persisted_server_runtime_state(&self.home.runtime_state());
        let Some(state) = state else {
            return LiveUnlink::NotRunning;
        };
        // A killed server leaves its record behind, and another process may own its port by now.
        if !is_process_alive(state.pid) {
            return LiveUnlink::ServerGone;
        }
        let path = "/api/connect/unlink";
        let why = match self.ask_server("relay:write", UNLINK_TIMEOUT, path).await {
            Ok(_) => return LiveUnlink::Done,
            Err(Failed::Refused(Failure(why))) => why,
            Err(Failed::NotConnected) => "The server refused the connection.".to_owned(),
            Err(Failed::Unanswered) => "The server gave no usable reply.".to_owned(),
        };
        LiveUnlink::Failed(why)
    }

    /// `checkLiveReachability`. `None` when no server answered.
    async fn check_reachability(&self) -> Option<Reachability> {
        // To sign in makes a database, and without a server there is no need for one.
        read_live_server_runtime_state(&self.home.runtime_state())?;
        let path = "/api/connect/reachability";
        let answer = self.ask_server("relay:read", CHECK_TIMEOUT, path).await;
        Reachability::decode(&answer.ok()?)
    }

    /// `waitForReachability`: whether the server that just started proved that others reach it.
    pub async fn wait_for_reachability(&self, terminal: &mut Terminal) -> bool {
        terminal.say("Checking Ortres Connect...");
        let deadline = Instant::now() + REACHABLE_WAIT;
        let mut last = None;
        loop {
            last = self.check_reachability().await.or(last);
            if matches!(last, Some(Reachability::Reachable { .. })) {
                terminal.say("✓ Ortres Connect is reachable.");
                return true;
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(REACHABLE_RETRY).await;
        }
        let text = match last {
            Some(last) => format_result(&last),
            None => "✕ Could not check Ortres Connect\n  The Ortres server on this machine did not answer.\n  Fix: run `t3 service status`, then `t3 connect status`.".to_owned(),
        };
        terminal.warn(&alert_box(&text, terminal.has_color));
        false
    }

    /// `unlinkRelayEnvironment`.
    async fn unlink_relay(&self, login: &str) -> Result<RelayUnlink, String> {
        let token = match self.credential.existing().await {
            Ok(Some(token)) => token,
            Ok(None) => return Ok(RelayUnlink::NotSignedIn),
            Err(CliCredentialError::RequiresLogin) => {
                return Err(format!(
                    "The sign-in expired. Run `{login}` to authorize again."
                ));
            }
            Err(CliCredentialError::Failed(why)) => {
                return Err(format!("The stored sign-in cannot be used: {why}."));
            }
        };
        let state_dir = &self.home.state_dir;
        let identity = make_identity(state_dir, &state_dir.join("environment-id"))
            .map_err(|_| "The id of this environment cannot be read.")?;
        let unusable = "The address of the relay is not usable.";
        let relay_url = self.outside.config.relay_url.as_deref().ok_or(unusable)?;
        let mut url = Url::parse(relay_url).map_err(|_| unusable)?;
        url.path_segments_mut()
            .map_err(|()| unusable)?
            .clear()
            .extend(["v1", "client", "environment-links"])
            .push(identity.get_environment_id());
        let call = RelayCall {
            method: Method::DELETE,
            url: url.into(),
            token: &token,
            payload: None,
            timeout: RELAY_TIMEOUT,
        };
        let answer = call_relay(&self.outside.http, call, now_ms()).await;
        let answer = answer.map_err(|error| error.description)?;
        match answer["ok"].as_bool() {
            Some(true) => Ok(RelayUnlink::Revoked),
            Some(false) => Ok(RelayUnlink::NotLinked),
            None => Err("The relay gave no usable answer.".to_owned()),
        }
    }

    /// `disconnectCloud`.
    pub async fn disconnect(
        &self,
        signs_out: bool,
        hints: &DisconnectHints,
        terminal: &mut Terminal,
    ) -> Result<LiveUnlink, Failure> {
        let removed = self.link.remove(CLOUD_CLI_DESIRED_LINK_SECRET);
        removed.map_err(not_stored)?;
        let live = self.unlink_server().await;
        let relay = self.unlink_relay(&hints.login).await;
        self.link
            .clear()
            .map_err(|_| Failure("Could not remove environment relay configuration.".to_owned()))?;
        if signs_out {
            self.credential.clear().await.map_err(|_| {
                Failure("Could not remove the stored Ortres Connect CLI credential.".to_owned())
            })?;
        }

        if let LiveUnlink::Failed(why) = &live {
            terminal.warn(&format!(
                "Ortres Connect is disabled, but the running server could not stop its tunnel.\nRestart that server to stop the connector.\nReason: {why}"
            ));
        } else {
            terminal.say("Ortres Connect is disabled locally.");
        }
        // Nothing else stops the connector of a killed server.
        if live == LiveUnlink::ServerGone {
            terminal.warn("The server that ran Ortres Connect is gone, but its cloudflared process may still be running.\nStop that process if it is.");
        }
        match relay {
            Err(why) => {
                let text = if signs_out {
                    "Could not revoke the relay-side environment record before signing out.\nThe stored CLI authorization was still removed locally.".to_owned()
                } else {
                    format!(
                        "Could not revoke the relay-side environment record yet.\nRun `{}` again when the relay is reachable, or deregister it from the Ortres Connect page of your T3 account.",
                        hints.unlink
                    )
                };
                terminal.warn(&format!("{text}\nReason: {why}"));
            }
            Ok(RelayUnlink::NotSignedIn) => {
                terminal.warn(&format!(
                    "The relay-side environment record was not revoked.\nDeregister it from the Ortres Connect page of your T3 account, or run `{}` and retry.",
                    hints.login
                ));
            }
            Ok(RelayUnlink::Revoked) => {
                terminal.say("Revoked the relay-side environment record.");
            }
            Ok(RelayUnlink::NotLinked) => {}
        }
        if signs_out {
            terminal.say("Signed out of Ortres Connect locally.\nThe background service is managed separately with `t3 service`.");
        }
        Ok(live)
    }

    async fn is_signed_in(&self) -> Result<bool, Failure> {
        let is_stored = self.credential.is_stored().await;
        is_stored.map_err(|_| Failure(UNREADABLE_CREDENTIAL.to_owned()))
    }

    async fn publish(
        &self,
        is_enabled: bool,
        login: &str,
        terminal: &mut Terminal,
    ) -> Result<(), Failure> {
        let value = if is_enabled { "true" } else { "false" };
        let set = self.link.set(PUBLISH_AGENT_ACTIVITY_SECRET, value);
        set.map_err(not_stored)?;
        let linked = self.link.text(CLOUD_LINKED_USER_ID).map_err(not_stored)?;
        let desired = self.link.desired().map_err(not_stored)?;
        if !is_enabled {
            // The next start would make a link that only publishes. A managed one has the tunnel too.
            if linked.is_none() && desired == Some(DesiredLink::PublishOnly) {
                let removed = self.link.remove(CLOUD_CLI_DESIRED_LINK_SECRET);
                removed.map_err(not_stored)?;
                terminal.say("Cancelled the pending publish-only Ortres Connect link.");
            }
            terminal.say("Publishing agent activity disabled.");
            return Ok(());
        }
        terminal.say("Publishing agent activity enabled.");
        if linked.is_some() {
            return Ok(());
        }
        if !self.is_signed_in().await? {
            terminal.say(&format!(
                "Run `{login}` first so this environment can be authorized to publish."
            ));
        } else if desired.is_some() {
            terminal.say("An Ortres Connect link is already pending. Start T3 to finish provisioning it; publishing starts once it links.");
        } else {
            let wanted = self.link.set_desired(DesiredLink::PublishOnly);
            wanted.map_err(not_stored)?;
            terminal.say("Restart T3 to finish authorizing this environment to publish (no managed tunnel is created).");
        }
        Ok(())
    }

    async fn status(&self) -> Result<ConnectStatus, Failure> {
        let text = |name: &str| self.link.text(name).map_err(not_stored);
        let desired = self.link.desired().map_err(not_stored)?;
        // A link that an app made has a tunnel, and nothing that says the commands asked for it.
        let has_tunnel = self.link.stored_tunnel().map_err(not_stored)?.is_some();
        let is_desired = desired.is_some() || has_tunnel;
        let is_publish_only = desired == Some(DesiredLink::PublishOnly);
        let has_relay_credential = text(RELAY_ENVIRONMENT_CREDENTIAL_SECRET)?.is_some();
        let user_id = text(CLOUD_LINKED_USER_ID)?;
        let publishes = text(PUBLISH_AGENT_ACTIVITY_SECRET)?;
        let reachability = if is_desired && !is_publish_only {
            self.check_reachability().await
        } else {
            None
        };
        Ok(ConnectStatus {
            is_desired,
            is_authorized: self.is_signed_in().await? || has_relay_credential,
            is_revoked: user_id.is_some() && text(CLOUD_LINK_REVOKED)?.is_some(),
            user_id,
            relay_url: text(RELAY_URL_SECRET)?,
            publishes: is_agent_activity_publishing_enabled_value(publishes.as_deref()),
            relay_client: self.outside.relay_tool.status().await,
            is_publish_only,
            reachability,
        })
    }
}

/// `formatAlertBox`.
fn alert_box(text: &str, has_color: bool) -> String {
    let width = text.lines().map(|line| line.chars().count()).max();
    let width = width.unwrap_or_default();
    let edge = "─".repeat(width + 2);
    let mut lines = vec![format!("┌{edge}┐")];
    lines.extend(text.lines().map(|line| format!("│ {line:width$} │")));
    lines.push(format!("└{edge}┘"));
    if has_color {
        let red = lines.iter().map(|line| format!("\x1b[1;31m{line}\x1b[0m"));
        lines = red.collect();
    }
    lines.join("\n")
}

/// `CloudCliStatus`.
struct ConnectStatus {
    is_desired: bool,
    is_authorized: bool,
    is_revoked: bool,
    user_id: Option<String>,
    relay_url: Option<String>,
    publishes: bool,
    /// As `cloud.getRelayClientStatus` answers.
    relay_client: Value,
    is_publish_only: bool,
    /// `None` when no server answered, or when no tunnel is wanted.
    reachability: Option<Reachability>,
}

fn relay_client_lines(client: &Value) -> Vec<String> {
    let text = |name: &str| client[name].as_str().unwrap_or_default();
    match text("status") {
        "available" => {
            let source = match text("source") {
                "path" => "PATH",
                "managed" => "managed install",
                _ => "configured override",
            };
            vec![
                format!("  Relay client: available via {source}"),
                format!("    Path: {}", text("executablePath")),
                format!("    Version: {}", text("version")),
            ]
        }
        "missing" => vec!["  Relay client: not installed".to_owned()],
        _ => {
            let (platform, arch) = (text("platform"), text("arch"));
            vec![
                format!("  Relay client: unsupported on {platform}-{arch}"),
                format!("    Managed version: {}", text("version")),
            ]
        }
    }
}

impl ConnectStatus {
    fn json(&self) -> Value {
        json!({
            "desired": self.is_desired,
            "authenticated": self.is_authorized,
            "linked": self.user_id.is_some(),
            "revoked": self.is_revoked,
            "cloudUserId": self.user_id,
            "relayUrl": self.relay_url,
            "publishAgentActivity": self.publishes,
            "relayClient": self.relay_client,
            "linkMode": if self.is_publish_only { "publish_only" } else { "managed" },
            "reachability": self.reachability,
        })
    }

    fn next_step(&self, link: &str) -> Option<String> {
        if self.is_desired && self.user_id.is_some() && !self.is_revoked {
            return None;
        }
        Some(if !self.is_authorized {
            format!("Run `{link}` to authorize and enable Ortres Connect.")
        } else if self.is_revoked {
            format!("Run `{link}` to link this environment again.")
        } else if !self.is_desired {
            format!("Run `{link}` to enable Ortres Connect.")
        } else if self.is_publish_only {
            "Start T3 to provision the environment link.".to_owned()
        } else {
            "Start T3 to provision the environment link and launch its managed tunnel.".to_owned()
        })
    }

    /// `formatCloudStatus`, with the commands that it names.
    fn text(&self, link: &str, service_status: &str) -> String {
        let provisioned = if self.is_revoked {
            "removed from Ortres Connect"
        } else if self.user_id.is_some() {
            "provisioned"
        } else if self.is_desired && self.is_authorized {
            "pending server startup"
        } else {
            "not provisioned"
        };
        let exposure = match (self.is_desired, self.is_publish_only) {
            (true, true) => "publish-only",
            (true, false) => "enabled",
            (false, _) => "disabled",
        };
        let authorization = if self.is_authorized {
            "stored credential"
        } else {
            "missing"
        };
        let relay = self.relay_url.as_deref().unwrap_or("not provisioned");
        let publishes = if self.publishes {
            "enabled"
        } else {
            "disabled"
        };
        let mut lines = vec![
            "Ortres Connect".to_owned(),
            format!("  Exposure: {exposure}"),
            format!("  Authorization: {authorization}"),
            format!("  Environment link: {provisioned}"),
            format!("  Relay: {relay}"),
            format!("  Publish agent activity: {publishes}"),
        ];
        lines.extend(relay_client_lines(&self.relay_client));
        if self.is_desired {
            lines.push(String::new());
            lines.push(match &self.reachability {
                _ if self.is_publish_only => "This link only publishes agent activity. Remote access through Ortres Connect is off, so other devices need their own route to this machine, such as LAN or Tailscale.".to_owned(),
                None => format!("No running server answered, so reachability was not checked. Check the background service with `{service_status}`."),
                Some(reachable @ Reachability::Reachable { .. }) => format!(
                    "✓ Other devices can reach this machine · {}",
                    format_result(reachable)
                ),
                Some(unreachable) => format_result(unreachable),
            });
        }
        if let Some(next) = self.next_step(link) {
            lines.extend([String::new(), format!("Next: {next}")]);
        }
        lines.join("\n")
    }
}

async fn answer(
    invocation: &Invocation,
    host: &Host,
    connect: &Connect<'_>,
    terminal: &mut Terminal,
) -> Result<(), Failure> {
    let command = |name: &str| command(invocation, host, name, &[]);
    let is_headless = invocation.is_on("headless");
    match invocation.path[..] {
        [_, "login"] => {
            terminal.say("Ortres Connect\n");
            let identity = connect.authorize(is_headless, terminal).await?;
            terminal.say(&format!("✓ Signed in{}", connected_as(identity.as_deref())));
        }
        [_, "link"] => {
            terminal.say("Ortres Connect\n");
            let is_publish_only = invocation.is_on("publish-only");
            let options = LinkOptions {
                is_headless,
                is_publish_only,
                installs_quietly: false,
            };
            let Some(identity) = connect.link(options, terminal).await? else {
                return Ok(());
            };
            let purpose = if is_publish_only {
                "publish agent activity (no managed tunnel)"
            } else {
                "make this machine reachable"
            };
            let running = read_live_server_runtime_state(&connect.home.runtime_state()).is_some();
            let next = if running {
                let restart = command("service restart");
                format!(
                    "A T3 Code server is already running. Restart it to {purpose}: run `{restart}` for the background service, or stop the server and start it again."
                )
            } else if is_publish_only {
                format!("Start T3 to {purpose}.")
            } else {
                let serve = command("serve");
                format!("Start the server with `{serve}` to {purpose}.")
            };
            let who = connected_as(identity.as_deref());
            terminal.say(&format!("✓ Authorized{who}\n\nNext\n  {next}"));
        }
        [_, "publish"] => {
            let login = command("connect login");
            let is_enabled = !invocation.is_on("disable");
            connect.publish(is_enabled, &login, terminal).await?;
        }
        [_, "status"] => {
            let status = connect.status().await?;
            if invocation.is_on("json") {
                terminal.say(json_text(&status.json()).trim_end());
            } else {
                let (link, service) = (command("connect link"), command("service status"));
                terminal.say(&status.text(&link, &service));
            }
        }
        [_, name] => {
            let hints = DisconnectHints {
                unlink: command("connect unlink"),
                login: command("connect login"),
            };
            connect
                .disconnect(name == "logout", &hints, terminal)
                .await?;
        }
        _ => {}
    }
    Ok(())
}

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    let home = Home::find(host, invocation.flag("base-dir"))?;
    let outside = Outside::of_process(&home, host);
    outside.refuse_without_config()?;
    // The others stay, so that a machine can leave what a policy turned off.
    let turns_on = match invocation.path[..] {
        [_, "login" | "link"] => true,
        [_, "publish"] => !invocation.is_on("disable"),
        _ => false,
    };
    if turns_on {
        refuse_managed_policy().await?;
    }
    home.make_folders().await?;
    let connect = Connect::open(&home, &outside)?;
    let mut terminal = Terminal::of_process(host);
    answer(invocation, host, &connect, &mut terminal).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "connect_tests.rs"]
pub mod tests;
