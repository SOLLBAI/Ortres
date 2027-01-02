//! The keeper: starts the servers, starts them again after a crash, and ends them with its owner.
//!
//! It follows the Electron app (apps/desktop/src/backend/DesktopBackendManager.ts): ortresd gets
//! the bootstrap envelope and is the whole server.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{BufRead as _, BufReader, PipeReader, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{ExitCode, ExitStatus};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use ortres_shared::database_migration_log::{
    DATABASE_MIGRATION_PROGRESS_MESSAGE, DATABASE_MIGRATIONS_FINISHED_MESSAGE,
    DATABASE_MIGRATIONS_STARTED_MESSAGE,
};
use ortres_shared::startup_progress::parse_startup_progress;
use serde_json::json;

use super::Programs;
use super::child::{Child, ENVELOPE_DESCRIPTOR, Launch};
use super::home::Home;
use super::log::Log;
use super::protocol::{Event, Start};
use super::sign_in::Proof;

/// Without the time a database migration takes.
const READY_TIMEOUT: Duration = Duration::from_secs(3 * 60);
const FIRST_DELAY: Duration = Duration::from_millis(500);
const LONGEST_DELAY: Duration = Duration::from_secs(10);
/// Starts in a row that fail before the user is told.
const QUIET_FAILURES: u32 = 2;
/// For an earlier keeper that is still ending its servers.
const LOCK_TIMEOUT: Duration = Duration::from_secs(30);

const STARTING_POLL: Duration = Duration::from_millis(100);
const RUNNING_POLL: Duration = Duration::from_secs(1);

/// The one the Electron app starts looking at (`DEFAULT_DESKTOP_BACKEND_PORT`).
const FIXED_PORT: u16 = 3773;
const PORT_TIMEOUT: Duration = Duration::from_millis(200);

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
    /// ortresd listens. Its providers start before anybody can sign in.
    Serving,
    /// ortresd runs, and this version of it signs nobody in.
    NobodySignsIn,
    Migrating,
    /// The server is still copying or checking its data before it is ready.
    Progress(String),
}

/// Why the server of one start is not running any more.
enum Ended {
    OwnerGone,
    /// Starting again cannot help.
    ForGood(String),
    /// A policy of the computer refuses this start.
    Refused(String),
    Crashed {
        reason: String,
        was_ready: bool,
    },
}

impl Ended {
    fn start_failed(reason: impl Into<String>) -> Self {
        Self::Crashed {
            reason: reason.into(),
            was_ready: false,
        }
    }
}

/// The processes of one start.
#[derive(Default)]
struct Servers {
    server: Option<Child>,
}

impl Servers {
    fn stop(&mut self) {
        if let Some(mut server) = self.server.take() {
            server.end_tree();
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
        loop {
            let mut servers = Servers::default();
            let ended = self.run_once(&mut servers);
            servers.stop();
            let (reason, was_ready) = match ended {
                Ended::OwnerGone => return,
                Ended::Refused(reason) => {
                    if self.fall_back(&reason) {
                        failures = 0;
                        continue;
                    }
                    self.give_up(reason);
                    return;
                }
                Ended::ForGood(reason) => {
                    self.give_up(reason);
                    return;
                }
                Ended::Crashed { reason, was_ready } => (reason, was_ready),
            };
            let tail = self.log.take_tail();
            self.log.write("app", &reason);
            if was_ready {
                failures = 0;
                // It works, so a later crash does not speak against it.
                self.start.fallback = None;
            }
            failures += 1;
            if failures >= QUIET_FAILURES && self.fall_back(&reason) {
                failures = 0;
                continue;
            }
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

    fn give_up(&mut self, reason: String) {
        self.log.write("app", &reason);
        tell(&Event::Failed { reason });
        while !self.owner_gone {
            self.pause(LONGEST_DELAY);
        }
    }

    /// Goes back to the exposure that worked; `false` when there is none to go back to.
    fn fall_back(&mut self, reason: &str) -> bool {
        let Some(fallback) = self.start.fallback.take() else {
            return false;
        };
        self.log.write("app", reason);
        self.start.exposure = fallback;
        self.port = None;
        tell(&Event::FellBack {
            reason: reason.to_owned(),
        });
        true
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

    /// Starts everything and waits until it answers; the address it answers at.
    fn start_servers(&mut self, servers: &mut Servers) -> Result<String, Ended> {
        let port = self
            .free_port()
            .map_err(|error| Ended::start_failed(format!("Could not find a port: {error}")))?;
        let address = format!("http://{}:{port}", Ipv4Addr::LOCALHOST);
        let program = self.programs.ortresd();
        servers.server = Some(self.start_server(port).map_err(|error| {
            Ended::start_failed(format!("Could not start {}: {error}", program.display()))
        })?);
        self.wait_until_ready(servers, &address)?;
        Ok(address)
    }

    fn free_port(&mut self) -> std::io::Result<u16> {
        let fixed = self.start.exposure.wants_fixed_port();
        let kept = self.port.filter(|port| is_free(*port));
        let found = kept.or_else(|| {
            fixed
                .then(|| (FIXED_PORT..=u16::MAX).find(|port| is_free(*port)))
                .flatten()
        });
        let port = match found {
            Some(port) => port,
            None => TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
                .local_addr()?
                .port(),
        };
        self.port = Some(port);
        Ok(port)
    }

    fn start_server(&self, port: u16) -> std::io::Result<Child> {
        let mut arguments: Vec<OsString> = Vec::new();
        let mut environment = self.environment();
        arguments.push("--without-node".into());
        if self.programs.web_app().is_dir() {
            arguments.push("--static-dir".into());
            arguments.push(self.programs.web_app().into());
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
        let secrets = &self.start.secrets;
        let exposure = self.start.exposure;
        // `DesktopBackendBootstrap` in packages/contracts.
        let envelope = json!({
            "mode": "desktop",
            "noBrowser": true,
            "port": port,
            "t3Home": self.home.folder(),
            "host": exposure.host().to_string(),
            "desktopBootstrapToken": secrets.token,
            "desktopBootstrapSecret": secrets.bootstrap,
            "desktopReadinessSecret": secrets.readiness,
            "tailscaleServeEnabled": exposure.serve,
            "tailscaleServePort": exposure.serve_port,
        });
        let (theirs, mut ours) = std::io::pipe()?;
        // It fits in the pipe's buffer, and the server waits only a second for it.
        writeln!(ours, "{envelope}")?;
        drop(ours);
        self.launch(&arguments, &environment, theirs)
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
        arguments: &[OsString],
        environment: &[(OsString, OsString)],
        envelope: PipeReader,
    ) -> std::io::Result<Child> {
        let (output, stdout) = std::io::pipe()?;
        let (errors, stderr) = std::io::pipe()?;
        let user_home = ortres_shared::host_process::home_directory();
        // Before the server, which nothing would hold if one of these failed after it.
        self.read(output)?;
        self.read(errors)?;
        Launch {
            program: &self.programs.ortresd(),
            arguments,
            environment,
            // As the Electron app does: agents without a project start there.
            folder: Path::new(&user_home),
            envelope: Some(envelope),
            stdout,
            stderr,
        }
        .spawn()
    }

    /// Logs what the server prints and picks out what matters here.
    fn read(&self, output: PipeReader) -> std::io::Result<()> {
        let (log, sender, attempt) = (Arc::clone(&self.log), self.sender.clone(), self.attempt);
        std::thread::Builder::new()
            .name("server output".to_owned())
            .spawn(move || {
                let mut output = BufReader::new(output);
                let mut bytes = Vec::new();
                while matches!(output.read_until(b'\n', &mut bytes), Ok(read) if read > 0) {
                    let line = String::from_utf8_lossy(&bytes);
                    let said = understand(line.trim_end());
                    log.write("server", &line);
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
        let mut serving = false;
        let mut deadline = Instant::now() + READY_TIMEOUT;
        let mut last_progress: Option<String> = None;
        loop {
            match self.listen(STARTING_POLL) {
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
                Some(Said::Migrating) => {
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
            if serving && proof.is_given() && proof.sign_in_is_open() {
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
        }
    }
}

/// Whether nothing listens at `port`, neither on loopback alone nor on every interface. It only
/// ever listens on loopback itself.
fn is_free(port: u16) -> bool {
    let local = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&local, PORT_TIMEOUT).is_err() && TcpListener::bind(local).is_ok()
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
        Some(EXIT_POLICY) => Ended::Refused(
            "This computer's administrator has set a policy the server cannot follow".to_owned(),
        ),
        code => Ended::Crashed {
            reason: code.map_or_else(
                || "The server ended".to_owned(),
                |code| format!("The server ended with code {code}"),
            ),
            was_ready,
        },
    })
}

fn understand(line: &str) -> Option<Said> {
    if let Some(progress) = parse_startup_progress(line) {
        return Some(Said::Progress(progress.message));
    }
    if line.starts_with("Serving the web app at ") {
        return Some(Said::Serving);
    }
    if line.starts_with("Nobody can sign in here yet") {
        return Some(Said::NobodySignsIn);
    }
    if line.contains(DATABASE_MIGRATIONS_FINISHED_MESSAGE) {
        return Some(Said::Migrating);
    }
    [
        DATABASE_MIGRATIONS_STARTED_MESSAGE,
        DATABASE_MIGRATION_PROGRESS_MESSAGE,
        // ortresd says no end of it.
        "Reclaiming database space",
    ]
    .iter()
    .any(|start| line.contains(start))
    .then_some(Said::Migrating)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_out_what_the_servers_say() {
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
            Some(Said::Migrating)
        ));
        assert!(matches!(
            understand("INFO Running database migrations"),
            Some(Said::Migrating)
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
        assert!(understand("hello").is_none());
    }
}
