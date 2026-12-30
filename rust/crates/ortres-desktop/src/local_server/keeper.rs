//! The keeper: starts the servers, starts them again after a crash, and ends them with its owner.
//!
//! It follows the Electron app (apps/desktop/src/backend/DesktopBackendManager.ts and
//! packages/shared/src/ortresdAttach.ts): ortresd attaches first, Node gets what it says and the
//! bootstrap envelope, and a start that ortresd fails goes on with Node alone.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{BufRead as _, BufReader, PipeReader, PipeWriter, Write as _};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, ExitStatus};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use ortres_shared::database_migration_log::{
    DATABASE_MIGRATION_PROGRESS_MESSAGE, DATABASE_MIGRATIONS_FINISHED_MESSAGE,
    DATABASE_MIGRATIONS_STARTED_MESSAGE,
};
use ortres_shared::startup_progress::parse_startup_progress;
use serde::Deserialize;
use serde_json::json;

use super::Programs;
use super::child::{Child, ENVELOPE_DESCRIPTOR, Launch, STOP_GRACE};
use super::home::Home;
use super::log::Log;
use super::protocol::{Event, Start};
use super::sign_in::Proof;

const ATTACH_TIMEOUT: Duration = Duration::from_secs(5);
/// From Node's listener to ortresd's.
const FRONT_TIMEOUT: Duration = Duration::from_secs(10);
/// Without the time a database migration takes.
const READY_TIMEOUT: Duration = Duration::from_secs(3 * 60);
const CRASH_WINDOW: Duration = Duration::from_secs(10 * 60);
const FIRST_DELAY: Duration = Duration::from_millis(500);
const LONGEST_DELAY: Duration = Duration::from_secs(10);
/// Starts in a row that fail before the user is told.
const QUIET_FAILURES: u32 = 2;
/// For an earlier keeper that is still ending its servers.
const LOCK_TIMEOUT: Duration = Duration::from_secs(30);

const STARTING_POLL: Duration = Duration::from_millis(100);
const RUNNING_POLL: Duration = Duration::from_secs(1);

/// The server's own exit codes (apps/server/src/cli/server.ts).
const EXIT_POLICY: i32 = 77;
const EXIT_HOME_TAKEN: i32 = 78;

/// Variables that would change what this app decided, under both names the servers read. The first
/// ones are the Electron app's list (`DESKTOP_BACKEND_ENV_NAMES`).
const DROPPED_VARIABLES: [&str; 23] = [
    "PORT",
    "MODE",
    "NO_BROWSER",
    "HOST",
    "DESKTOP_WS_URL",
    "DESKTOP_LAN_HOST",
    "DESKTOP_HTTPS_ENDPOINTS",
    "TAILSCALE_SERVE",
    "TAILSCALE_SERVE_PORT",
    "HOME",
    "LAN",
    "MTLS",
    // Any of these turns mTLS on, and this app speaks plain HTTP to its own server.
    "TLS_CERT",
    "TLS_KEY",
    "TLS_CA",
    "BOOTSTRAP_FD",
    "ORTRESD",
    "ORTRESD_URL",
    "SIDECAR_PORT",
    "SIDECAR_SECRET",
    "STATIC_DIR",
    "CLI_PATH",
    "NATIVE_STARTED_FILE",
];

enum Signal {
    OwnerGone,
    /// From the servers of one start.
    Said(u32, Said),
}

enum Said {
    Attached(Attached),
    /// Node listens for ortresd.
    Listening,
    /// The public port of ortresd in front of Node.
    FrontReady(u16),
    /// ortresd alone listens. Its providers start before anybody can sign in.
    Serving,
    /// ortresd alone runs, and this version of it signs nobody in.
    NobodySignsIn,
    Migrating(bool),
    /// The server is still copying or checking its data before it is ready.
    Progress(String),
}

/// ortresd's attach line (rust/crates/ortresd/src/attach.rs).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attached {
    internal_port: u16,
    ortresd_url: String,
    secret: String,
    #[serde(default)]
    version: String,
}

#[derive(Deserialize)]
struct FrontPort {
    port: u16,
}

#[derive(Deserialize)]
struct FrontVersion {
    version: String,
}

/// Why the servers of one start are not running any more.
enum Ended {
    OwnerGone,
    /// Starting again cannot help.
    ForGood(String),
    /// ortresd did not get in front of Node, which can serve alone.
    FrontFailed(String),
    Crashed {
        reason: String,
        was_ready: bool,
        front: bool,
    },
}

impl Ended {
    fn start_failed(reason: impl Into<String>) -> Self {
        Self::Crashed {
            reason: reason.into(),
            was_ready: false,
            front: false,
        }
    }
}

type FrontInput = Arc<Mutex<Option<PipeWriter>>>;

/// The processes of one start.
#[derive(Default)]
struct Servers {
    front: Option<(Child, FrontInput)>,
    server: Option<Child>,
}

impl Servers {
    /// ortresd ends with its stdin, after it has ended the paid device sessions. Node goes first,
    /// so that both have their time at once.
    fn stop(&mut self) {
        let (mut server, front) = (self.server.take(), self.front.take());
        if let Some(server) = &mut server {
            server.end_tree();
        }
        if let Some((mut front, input)) = front {
            let deadline = Instant::now() + STOP_GRACE;
            loop {
                match input.try_lock() {
                    Ok(mut input) => {
                        input.take();
                        break;
                    }
                    Err(TryLockError::Poisoned(input)) => {
                        input.into_inner().take();
                        break;
                    }
                    // A write is stuck: ortresd does not read, and only its end frees the pipe.
                    Err(TryLockError::WouldBlock) if Instant::now() >= deadline => break,
                    Err(TryLockError::WouldBlock) => std::thread::sleep(STARTING_POLL),
                }
            }
            front.finish();
        }
        if let Some(mut server) = server {
            server.finish();
        }
    }
}

impl Drop for Servers {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Keeper {
    start: Start,
    programs: Programs,
    home: Home,
    log: Arc<Log>,
    sender: Sender<Signal>,
    signals: Receiver<Signal>,
    owner_gone: bool,
    /// Which start the signals have to come from.
    attempt: u32,
    /// Kept over restarts, so that connections come back by themselves.
    port: Option<u16>,
    /// ortresd has failed here. The marker file says so to later keepers.
    front_off: bool,
}

/// Runs until the process that started this one closes the pipe.
pub fn keep() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tell(&Event::Failed {
                reason: error.to_string(),
            });
            ExitCode::FAILURE
        }
    }
}

fn tell(event: &Event) {
    // Without an owner nobody is left to tell.
    if let Ok(line) = serde_json::to_string(event) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}").and_then(|()| out.flush());
    }
}

fn run() -> std::io::Result<()> {
    let mut owner = BufReader::new(std::io::stdin());
    let mut line = String::new();
    owner.read_line(&mut line)?;
    let start: Start = serde_json::from_str(&line)?;
    let (sender, signals) = channel();
    let owner_sender = sender.clone();
    std::thread::Builder::new()
        .name("owner".to_owned())
        .spawn(move || {
            let _ = std::io::copy(&mut owner, &mut std::io::sink());
            let _ = owner_sender.send(Signal::OwnerGone);
        })?;

    let home = Home::of_user(Some(&start.home)).map_err(std::io::Error::other)?;
    let logs = home.user_data().join("logs");
    std::fs::create_dir_all(&logs)?;
    let secrets = &start.secrets;
    let log = Log::new(
        logs.join("native-server.log"),
        vec![
            secrets.bootstrap.clone(),
            secrets.token.clone(),
            secrets.readiness.clone(),
        ],
    );
    let mut keeper = Keeper {
        programs: Programs(start.folder.clone()),
        start,
        home,
        log: Arc::new(log),
        sender,
        signals,
        owner_gone: false,
        attempt: 0,
        port: None,
        front_off: false,
    };
    let Some(_lock) = keeper.take_home()? else {
        return Ok(());
    };
    keeper.keep_running();
    Ok(())
}

impl Keeper {
    /// `None` when the owner has gone in the meantime.
    fn take_home(&mut self) -> std::io::Result<Option<File>> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.home.folder().join("server.lock"))?;
        let deadline = Instant::now() + LOCK_TIMEOUT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Some(file)),
                Err(std::fs::TryLockError::Error(error)) => return Err(error),
                Err(std::fs::TryLockError::WouldBlock) => {}
            }
            if Instant::now() >= deadline {
                return Err(std::io::Error::other(
                    "Another copy still runs a server in this data folder",
                ));
            }
            self.pause(STARTING_POLL);
            if self.owner_gone {
                return Ok(None);
            }
        }
    }

    fn keep_running(&mut self) {
        let mut failures = 0;
        let mut front_crashes: Vec<Instant> = Vec::new();
        loop {
            let mut servers = Servers::default();
            let ended = self.run_once(&mut servers);
            servers.stop();
            let (reason, was_ready, front) = match ended {
                Ended::OwnerGone => return,
                Ended::ForGood(reason) => {
                    self.log.write("app", &reason);
                    tell(&Event::Failed { reason });
                    while !self.owner_gone {
                        self.pause(LONGEST_DELAY);
                    }
                    return;
                }
                Ended::FrontFailed(reason) => {
                    self.log.write("app", &format!("ortresd is off: {reason}"));
                    self.give_up_front();
                    continue;
                }
                Ended::Crashed {
                    reason,
                    was_ready,
                    front,
                } => (reason, was_ready, front),
            };
            let tail = self.log.take_tail();
            self.log.write("app", &reason);
            if was_ready {
                failures = 0;
            }
            if front {
                front_crashes.retain(|crash| crash.elapsed() < CRASH_WINDOW);
                front_crashes.push(Instant::now());
                if front_crashes.len() >= 2 {
                    self.log
                        .write("app", "ortresd is off: it crashed a second time");
                    self.give_up_front();
                }
            }
            failures += 1;
            if failures > QUIET_FAILURES {
                let reason = [reason, tail].join("\n").trim_end().to_owned();
                tell(&Event::Failed { reason });
            }
            let doublings = (failures - 1).min(8);
            self.pause((FIRST_DELAY * 2_u32.pow(doublings)).min(LONGEST_DELAY));
            if self.owner_gone {
                return;
            }
        }
    }

    /// The next word of the servers of this start, if there is one within `time`.
    fn listen(&mut self, time: Duration) -> Option<Said> {
        let deadline = Instant::now() + time;
        while !self.owner_gone {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.signals.recv_timeout(left) {
                Ok(Signal::Said(attempt, said)) if attempt == self.attempt => return Some(said),
                Ok(Signal::Said(..)) => {}
                Ok(Signal::OwnerGone) => self.owner_gone = true,
                // This keeper holds a sender itself, so there is no other error.
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return None,
            }
        }
        None
    }

    fn pause(&mut self, time: Duration) {
        let deadline = Instant::now() + time;
        while !self.owner_gone && Instant::now() < deadline {
            self.listen(deadline.saturating_duration_since(Instant::now()));
        }
    }

    fn run_once(&mut self, servers: &mut Servers) -> Ended {
        self.attempt += 1;
        if self.owner_gone {
            return Ended::OwnerGone;
        }
        match self.start_servers(servers) {
            Ok(address) => self.watch(servers, address),
            Err(ended) => ended,
        }
    }

    fn uses_front(&self) -> bool {
        !self.start.without_node
            && !self.front_off
            && self.programs.ortresd().is_file()
            && !self.front_marker().is_some_and(|marker| marker.exists())
    }

    /// What the build says ortresd's version is.
    fn front_version(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.programs.ortresd_version()).ok()?;
        let version: FrontVersion = serde_json::from_str(&text).ok()?;
        Some(version.version).filter(|version| !version.is_empty())
    }

    /// Exists once this version of ortresd has failed here.
    fn front_marker(&self) -> Option<PathBuf> {
        let version = self.front_version()?;
        let name: String = version
            .chars()
            .map(|c| match c {
                '.' | '-' | '+' => c,
                c if c.is_ascii_alphanumeric() => c,
                _ => '_',
            })
            .collect();
        Some(
            self.home
                .user_data()
                .join(format!("ortresd-fallback-{name}")),
        )
    }

    fn give_up_front(&mut self) {
        self.front_off = true;
        let made = self
            .front_marker()
            .map(|marker| std::fs::write(marker, ""))
            .unwrap_or_else(|| Err(std::io::Error::other("its version is not known")));
        if let Err(error) = made {
            self.log
                .write("app", &format!("Could not turn ortresd off: {error}"));
        }
    }

    /// Starts everything and waits until it answers; the address it answers at.
    fn start_servers(&mut self, servers: &mut Servers) -> Result<String, Ended> {
        let port = self
            .free_port()
            .map_err(|error| Ended::start_failed(format!("Could not find a port: {error}")))?;
        let address = format!("http://{}:{port}", Ipv4Addr::LOCALHOST);
        let attached = if self.uses_front() {
            Some(self.attach_front(servers)?)
        } else {
            None
        };
        let program = if self.start.without_node {
            self.programs.ortresd()
        } else {
            self.programs.node_server()
        };
        let input = servers.front.as_ref().map(|(_, input)| Arc::clone(input));
        servers.server = Some(
            self.start_server(&program, port, attached.as_ref(), input)
                .map_err(|error| {
                    Ended::start_failed(format!("Could not start {}: {error}", program.display()))
                })?,
        );
        self.wait_until_ready(servers, &address)?;
        Ok(address)
    }

    fn free_port(&mut self) -> std::io::Result<u16> {
        let listener = self
            .port
            .and_then(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok())
            .map_or_else(|| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)), Ok)?;
        let port = listener.local_addr()?.port();
        self.port = Some(port);
        Ok(port)
    }

    fn start_front(&self) -> std::io::Result<(Child, FrontInput)> {
        let (stdin, input) = std::io::pipe()?;
        let child = self.launch(
            "ortresd",
            &self.programs.ortresd(),
            &["--attach".into()],
            &self.environment(),
            (Some(stdin), None),
            None,
        )?;
        Ok((child, Arc::new(Mutex::new(Some(input)))))
    }

    fn attach_front(&mut self, servers: &mut Servers) -> Result<Attached, Ended> {
        let failed = Ended::FrontFailed;
        let Some(expected) = self.front_version() else {
            return Err(failed("the package does not say its version".to_owned()));
        };
        let started = self
            .start_front()
            .map_err(|error| failed(format!("it did not start: {error}")))?;
        let (front, _) = servers.front.insert(started);

        let deadline = Instant::now() + ATTACH_TIMEOUT;
        loop {
            match self.listen(STARTING_POLL) {
                Some(Said::Attached(attached)) if attached.version == expected => {
                    self.log.hide(&attached.secret);
                    return Ok(attached);
                }
                Some(Said::Attached(attached)) => {
                    return Err(failed(format!(
                        "it is version {}, not {expected}",
                        attached.version
                    )));
                }
                _ if self.owner_gone => return Err(Ended::OwnerGone),
                _ if front.has_ended() => return Err(failed("it ended at once".to_owned())),
                _ if Instant::now() >= deadline => {
                    return Err(failed("it did not attach in time".to_owned()));
                }
                _ => {}
            }
        }
    }

    fn start_server(
        &self,
        program: &Path,
        port: u16,
        attached: Option<&Attached>,
        input: Option<FrontInput>,
    ) -> std::io::Result<Child> {
        let mut arguments: Vec<OsString> = Vec::new();
        let mut environment = self.environment();
        if self.start.without_node {
            arguments.push("--without-node".into());
            if self.programs.web_app().is_dir() {
                arguments.push("--static-dir".into());
                arguments.push(self.programs.web_app().into());
            }
        }
        let always: [OsString; 4] = [
            "--bootstrap-fd".into(),
            ENVELOPE_DESCRIPTOR.into(),
            // An argument wins over everything a machine may have set.
            "--base-dir".into(),
            self.home.folder().into(),
        ];
        arguments.extend(always);
        for (name, helper) in [
            ("M3_AGENT_HOST_PATH", self.programs.agent_host()),
            ("T3_ACP_MCP_BRIDGE_PATH", self.programs.mcp_bridge()),
        ] {
            let is_set = environment.iter().any(|(set, _)| set == name);
            if !is_set && helper.is_file() {
                environment.push((name.into(), helper.into()));
            }
        }
        if let Some(attached) = attached {
            // Node reads these three only here, and removes them before it starts anything.
            let sidecar: [(OsString, OsString); 3] = [
                (
                    "ORTRES_SIDECAR_PORT".into(),
                    attached.internal_port.to_string().into(),
                ),
                (
                    "ORTRES_SIDECAR_SECRET".into(),
                    attached.secret.clone().into(),
                ),
                (
                    "ORTRES_ORTRESD_URL".into(),
                    attached.ortresd_url.clone().into(),
                ),
            ];
            environment.extend(sidecar);
        }
        let secrets = &self.start.secrets;
        // `DesktopBackendBootstrap` in packages/contracts.
        let envelope = json!({
            "mode": "desktop",
            "noBrowser": true,
            "port": port,
            "t3Home": self.home.folder(),
            "host": Ipv4Addr::LOCALHOST.to_string(),
            "desktopBootstrapToken": secrets.token,
            "desktopBootstrapSecret": secrets.bootstrap,
            "desktopReadinessSecret": secrets.readiness,
            "tailscaleServeEnabled": false,
            "tailscaleServePort": 443,
        });
        let (theirs, mut ours) = std::io::pipe()?;
        // It fits in the pipe's buffer, and the server waits only a second for it.
        writeln!(ours, "{envelope}")?;
        drop(ours);
        self.launch(
            "server",
            program,
            &arguments,
            &environment,
            (None, Some(theirs)),
            input,
        )
    }

    fn environment(&self) -> Vec<(OsString, OsString)> {
        std::env::vars_os()
            .filter(|(name, _)| {
                let name = name.to_string_lossy().to_uppercase();
                // Asks for a server of web app sources.
                if name == "VITE_DEV_SERVER_URL" {
                    return false;
                }
                let name = name
                    .strip_prefix("ORTRES_")
                    .or_else(|| name.strip_prefix("T3CODE_"));
                !name.is_some_and(|name| DROPPED_VARIABLES.contains(&name))
            })
            .collect()
    }

    fn launch(
        &self,
        name: &'static str,
        program: &Path,
        arguments: &[OsString],
        environment: &[(OsString, OsString)],
        (stdin, envelope): (Option<PipeReader>, Option<PipeReader>),
        copy_to: Option<FrontInput>,
    ) -> std::io::Result<Child> {
        let (output, stdout) = std::io::pipe()?;
        let (errors, stderr) = std::io::pipe()?;
        let user_home = ortres_shared::host_process::home_directory();
        // Before the server, which nothing would hold if one of these failed after it.
        self.read(name, output, copy_to)?;
        self.read(name, errors, None)?;
        Launch {
            program,
            arguments,
            environment,
            // As the Electron app does: agents without a project start there.
            folder: Path::new(&user_home),
            stdin,
            envelope,
            stdout,
            stderr,
        }
        .spawn()
    }

    /// Logs what a server prints, passes it on to ortresd and picks out what matters here.
    fn read(
        &self,
        name: &'static str,
        output: PipeReader,
        copy_to: Option<FrontInput>,
    ) -> std::io::Result<()> {
        let (log, sender, attempt) = (Arc::clone(&self.log), self.sender.clone(), self.attempt);
        std::thread::Builder::new()
            .name(format!("{name} output"))
            .spawn(move || {
                let mut output = BufReader::new(output);
                let mut bytes = Vec::new();
                while matches!(output.read_until(b'\n', &mut bytes), Ok(read) if read > 0) {
                    if let Some(input) = &copy_to
                        && let Ok(mut input) = input.lock()
                        && let Some(input) = input.as_mut()
                    {
                        // ortresd has ended, which the keeper sees by itself.
                        let _ = input.write_all(&bytes);
                    }
                    let line = String::from_utf8_lossy(&bytes);
                    let said = understand(line.trim_end());
                    if let Some(Said::Attached(attached)) = &said {
                        log.hide(&attached.secret);
                    }
                    log.write(name, &line);
                    if let Some(said) = said {
                        let _ = sender.send(Signal::Said(attempt, said));
                    }
                    bytes.clear();
                }
            })
            .map(drop)
    }

    fn wait_until_ready(&mut self, servers: &mut Servers, address: &str) -> Result<(), Ended> {
        let proof = Proof::new(address, &self.start.secrets.readiness)
            .map_err(|error| Ended::start_failed(error.to_string()))?;
        let has_front = servers.front.is_some();
        let (mut front_ready, mut serving) = (!has_front, false);
        let mut deadline = Instant::now() + READY_TIMEOUT;
        let mut front_deadline = None;
        let mut last_progress: Option<String> = None;
        loop {
            match self.listen(STARTING_POLL) {
                Some(Said::Listening) if !front_ready => {
                    front_deadline = Some(Instant::now() + FRONT_TIMEOUT);
                }
                Some(Said::FrontReady(port)) => {
                    if Some(port) != self.port {
                        return Err(Ended::FrontFailed(format!("it took port {port}")));
                    }
                    front_ready = true;
                }
                Some(Said::Serving) => {
                    serving = true;
                    deadline = Instant::now() + READY_TIMEOUT;
                }
                Some(Said::NobodySignsIn) => {
                    return Err(Ended::ForGood(
                        "This version of the server cannot sign this app in without Node"
                            .to_owned(),
                    ));
                }
                Some(Said::Migrating(_)) => {
                    deadline = Instant::now() + READY_TIMEOUT;
                }
                Some(Said::Progress(message)) => {
                    deadline = Instant::now() + READY_TIMEOUT;
                    if last_progress.as_deref() != Some(message.as_str()) {
                        tell(&Event::Progress {
                            message: message.clone(),
                        });
                        last_progress = Some(message);
                    }
                }
                _ => {}
            }
            if self.owner_gone {
                return Err(Ended::OwnerGone);
            }
            if let Some(ended) = server_ended(servers, false) {
                return Err(ended);
            }
            if let Some((front, _)) = &mut servers.front {
                if front.has_ended() {
                    return Err(Ended::FrontFailed("it ended before it served".to_owned()));
                }
                if !front_ready && front_deadline.is_some_and(|end| Instant::now() >= end) {
                    return Err(Ended::FrontFailed("it did not serve in time".to_owned()));
                }
            }
            let ready = if self.start.without_node {
                serving && proof.is_given() && proof.sign_in_is_open()
            } else {
                front_ready && proof.is_given()
            };
            if ready {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(Ended::start_failed("The server did not answer in time"));
            }
        }
    }

    fn watch(&mut self, servers: &mut Servers, address: String) -> Ended {
        // What it said while it started explains no later crash.
        self.log.take_tail();
        tell(&Event::Ready { address });
        loop {
            self.listen(RUNNING_POLL);
            if self.owner_gone {
                return Ended::OwnerGone;
            }
            if let Some(ended) = server_ended(servers, true) {
                return ended;
            }
            if let Some((front, _)) = &mut servers.front
                && front.has_ended()
            {
                return Ended::Crashed {
                    reason: "ortresd ended".to_owned(),
                    was_ready: true,
                    front: true,
                };
            }
        }
    }
}

fn server_ended(servers: &mut Servers, was_ready: bool) -> Option<Ended> {
    let status: Option<ExitStatus> = match servers.server.as_mut()?.try_wait() {
        Ok(None) => return None,
        Ok(status) => status,
        Err(_) => None,
    };
    Some(match status.and_then(|status| status.code()) {
        Some(EXIT_HOME_TAKEN) => {
            Ended::ForGood("Another Ortres server already uses this data folder".to_owned())
        }
        Some(EXIT_POLICY) => Ended::ForGood(
            "This computer's administrator has set a policy the server cannot follow".to_owned(),
        ),
        code => Ended::Crashed {
            reason: code.map_or_else(
                || "The server ended".to_owned(),
                |code| format!("The server ended with code {code}"),
            ),
            was_ready,
            front: false,
        },
    })
}

fn understand(line: &str) -> Option<Said> {
    if let Some(progress) = parse_startup_progress(line) {
        return Some(Said::Progress(progress.message));
    }
    if let Some(attached) = line.strip_prefix("ORTRESD_ATTACH ") {
        return serde_json::from_str(attached).ok().map(Said::Attached);
    }
    if let Some(port) = line.strip_prefix("ORTRESD_READY ") {
        let port: FrontPort = serde_json::from_str(port).ok()?;
        return Some(Said::FrontReady(port.port));
    }
    if line.starts_with("ORTRES_SIDECAR_LISTEN ") {
        return Some(Said::Listening);
    }
    if line.starts_with("Serving the web app at ") {
        return Some(Said::Serving);
    }
    if line.starts_with("Nobody can sign in here yet") {
        return Some(Said::NobodySignsIn);
    }
    if line.contains(DATABASE_MIGRATIONS_FINISHED_MESSAGE) {
        return Some(Said::Migrating(false));
    }
    [
        DATABASE_MIGRATIONS_STARTED_MESSAGE,
        DATABASE_MIGRATION_PROGRESS_MESSAGE,
        // Of ortresd alone, which says no end of it.
        "Reclaiming database space",
    ]
    .iter()
    .any(|start| line.contains(start))
    .then_some(Said::Migrating(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_out_what_the_servers_say() {
        let attach = r#"ORTRESD_ATTACH {"internalPort":7,"ortresdUrl":"ws://127.0.0.1:8/x","secret":"s","version":"0.1.0","mtls":false}"#;
        assert!(matches!(understand(attach), Some(Said::Attached(it))
            if it.internal_port == 7 && it.secret == "s" && it.version == "0.1.0"));
        assert!(matches!(
            understand(r#"ORTRESD_READY {"port":9}"#),
            Some(Said::FrontReady(9))
        ));
        assert!(matches!(
            understand("ORTRES_SIDECAR_LISTEN {}"),
            Some(Said::Listening)
        ));
        assert!(matches!(
            understand("Serving the web app at http://127.0.0.1:1 without Node."),
            Some(Said::Serving)
        ));
        assert!(matches!(
            understand("Nobody can sign in here yet, so only the web page itself loads."),
            Some(Said::NobodySignsIn)
        ));
        assert!(matches!(
            understand("Reclaiming database space. This can take minutes."),
            Some(Said::Migrating(true))
        ));
        assert!(matches!(
            understand("INFO Running database migrations"),
            Some(Said::Migrating(true))
        ));
        let progress = ortres_shared::startup_progress::StartupProgress {
            pid: 7,
            phase: ortres_shared::startup_progress::STARTUP_PHASE_COPYING.to_owned(),
            message: ortres_shared::startup_progress::STARTUP_COPYING_MESSAGE.to_owned(),
            sequence: 1,
            updated_at: 1,
        };
        let line = ortres_shared::startup_progress::startup_progress_line(&progress);
        assert!(matches!(
            understand(&line),
            Some(Said::Progress(message)) if message == ortres_shared::startup_progress::STARTUP_COPYING_MESSAGE
        ));
        assert!(understand("ORTRESD_READY {}").is_none());
        assert!(understand("hello").is_none());
    }
}
