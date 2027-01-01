//! `ortresd __ssh-tunnel`: one connection of the native app to a computer that it reaches over SSH.
//! Port of `packages/ssh/src/tunnel.ts`.
//!
//! The app writes a [`Start`] line and then an [`Answer`] for each password it is asked for, and
//! reads [`Event`] lines. The connection lives as long as its input: once that ends, also because
//! the app was killed, the tunnel closes and the server that was started over there stops.
//! Passwords stay in this process's memory and reach ssh through its environment.

mod scripts;

use std::cell::{Cell, RefCell};
use std::io::Write as _;
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ortres_shared::cli_release::{CLI_RELEASE_BASE_URL_ENV, cli_release_download_base_url};
use ortres_shared::host_process;
use ortres_shared::net::NetService;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use crate::forge::ssh::auth::{
    SshChildEnvironmentOptions, build_ssh_child_environment, is_ssh_agent_signing_failure,
    is_ssh_auth_failure,
};
use crate::forge::ssh::command::{
    DesktopSshEnvironmentTarget, RunSshCommandOptions, SpawnCommandFn, SpawnStdin, SpawnedOutput,
    base_ssh_args, build_ssh_host_spec, control_master_args, find_live_control_path,
    remote_state_key, resolve_ssh_command, resolve_ssh_target, run_ssh_command,
};

/// The first argument that selects this program.
pub const ARGUMENT: &str = "__ssh-tunnel";
/// The file that the SSH client of Windows hands to this executable to be told the password.
const ASKPASS_FILE: &str = "ssh-askpass.cjs";
const SECRET_VARIABLE: &str = "T3_SSH_AUTH_SECRET";

/// A first launch downloads the server and may wait for another one that does.
const LAUNCH_TIMEOUT_MS: u64 = 900_000;
const PROMPTS: u32 = 2;
/// ssh only binds the forward after it connects, which can take ConnectTimeout per dead address.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(90);
const LISTEN_PAUSE: Duration = Duration::from_millis(100);
const READY_TIMEOUT: Duration = Duration::from_secs(20);
/// Probes through the forward pay several link round trips, about 4s at a 1s RTT.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const WATCH_PAUSE: Duration = Duration::from_secs(30);
const ERROR_TAIL: usize = 16_384;
const RETRY: Duration = Duration::from_secs(1);
const RETRY_LONGEST: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Start {
    target: DesktopSshEnvironmentTarget,
    /// Names this app to the other computer, so that it stops no server of another one.
    launcher_id: Option<String>,
    /// Whether the app needs a code to sign in with. Without it the computer is known already, and
    /// one that does not answer is tried again.
    pair: bool,
}

/// No secret is the user's refusal.
#[derive(Deserialize)]
struct Answer {
    secret: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "event"
)]
enum Event {
    Prompt {
        destination: String,
        username: Option<String>,
        prompt: String,
    },
    Ready {
        address: String,
        pairing_token: Option<String>,
        /// What to save: the alias with the port that the app gave, not the one it has now.
        target: DesktopSshEnvironmentTarget,
    },
    /// It is tried again.
    Lost { message: String },
    /// The last event.
    Failed { message: String },
}

fn say(event: &Event) {
    let Ok(line) = serde_json::to_string(event) else {
        return;
    };
    let mut output = std::io::stdout().lock();
    // An app that is gone also ends the input.
    let _ = writeln!(output, "{line}").and_then(|()| output.flush());
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Problem {
    message: String,
    /// The user refused, or trying again cannot help.
    is_final: bool,
}

impl Problem {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_final: false,
        }
    }

    fn is_sign_in(&self) -> bool {
        is_ssh_auth_failure(&self.message)
    }
}

/// How ssh may sign in this time.
struct Auth {
    secret: Option<String>,
}

impl Auth {
    /// Without a password ssh must not ask for one: nobody would see it.
    fn batch_mode(&self) -> &'static str {
        if self.secret.is_some() { "no" } else { "yes" }
    }

    fn options(&self) -> RunSshCommandOptions {
        RunSshCommandOptions {
            auth_secret: self.secret.clone().map(Some),
            batch_mode: Some(self.batch_mode().to_owned()),
            interactive_auth: Some(self.secret.is_some()),
            ..RunSshCommandOptions::default()
        }
    }
}

/// The first value of this shape: a login shell may print something around it.
fn read_json<T: DeserializeOwned>(output: &str) -> Option<T> {
    output.match_indices('{').find_map(|(at, _)| {
        let mut values = serde_json::Deserializer::from_str(&output[at..]).into_iter();
        values.next()?.ok()
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Launched {
    remote_port: u16,
}

#[derive(Deserialize)]
struct Pairing {
    credential: String,
}

fn ssh(program: &str, arguments: &[String]) -> Command {
    let mut command = Command::new(program);
    command.args(arguments).kill_on_drop(true);
    command
}

/// Runs ssh to its end; ends it when the future is dropped.
fn spawner() -> SpawnCommandFn {
    Arc::new(|program, arguments, options| {
        Box::pin(async move {
            let mut command = ssh(&program, &arguments);
            for (name, value) in options.env {
                match value {
                    Some(value) => command.env(name, value),
                    None => command.env_remove(name),
                };
            }
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| error.to_string())?;
            let input = child.stdin.take();
            let feed = async {
                if let (Some(mut input), Some(SpawnStdin::Text(text))) = (input, options.stdin) {
                    // A shell that rejects the command closes it early; its exit code tells why.
                    let _ = input.write_all(text.as_bytes()).await;
                    let _ = input.shutdown().await;
                }
            };
            let ((), output) = tokio::join!(feed, child.wait_with_output());
            let output = output.map_err(|error| error.to_string())?;
            Ok(SpawnedOutput {
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                exit_code: output.status.code().map_or(-1, i64::from),
            })
        })
    })
}

/// A forward that the user's own ControlMaster holds. It stays when its ssh ends.
#[derive(Clone)]
struct MasterForward {
    control_path: String,
    forward: String,
}

struct Tunnel {
    child: Child,
    /// Its end closes the session that keeps ssh beside a ControlMaster.
    _input: Option<ChildStdin>,
    errors: JoinHandle<String>,
}

impl Tunnel {
    async fn ended(&mut self, alias: &str) -> Problem {
        let status = self.child.wait().await;
        // A program that ssh started may still hold the pipe.
        let errors = timeout(RETRY, &mut self.errors).await;
        let errors = errors.ok().and_then(Result::ok).unwrap_or_default();
        let errors = errors.trim();
        Problem::new(if errors.is_empty() {
            let code = status.ok().and_then(|status| status.code()).unwrap_or(-1);
            format!("SSH tunnel exited unexpectedly for {alias} (exit {code}).")
        } else {
            errors.to_owned()
        })
    }
}

async fn read_tail(mut from: impl tokio::io::AsyncRead + Unpin) -> String {
    let (mut tail, mut chunk) = (Vec::new(), [0; 1024]);
    while let Ok(read @ 1..) = from.read(&mut chunk).await {
        tail.extend_from_slice(&chunk[..read]);
        let extra = tail.len().saturating_sub(ERROR_TAIL);
        tail.drain(..extra);
    }
    String::from_utf8_lossy(&tail).into_owned()
}

struct Connection {
    spawn: SpawnCommandFn,
    client: reqwest::Client,
    /// What the app gave.
    wanted: DesktopSshEnvironmentTarget,
    /// The same with what ssh's settings say.
    target: DesktopSshEnvironmentTarget,
    launcher_id: Option<String>,
    runner: String,
    answers: mpsc::UnboundedReceiver<Answer>,
    secret: Option<String>,
    local_port: Cell<Option<u16>>,
    master_forward: RefCell<Option<MasterForward>>,
    was_ready: bool,
}

impl Connection {
    fn host(&self) -> String {
        build_ssh_host_spec(&self.target).unwrap_or_else(|_| self.target.alias.clone())
    }

    async fn run(
        &self,
        arguments: Vec<String>,
        script: String,
        options: RunSshCommandOptions,
    ) -> Result<String, Problem> {
        let options = RunSshCommandOptions {
            remote_command_args: Some(arguments),
            stdin: Some(script),
            ..options
        };
        run_ssh_command(
            &self.spawn,
            host_process::platform(),
            &self.target,
            &options,
        )
        .await
        .map(|result| result.stdout)
        .map_err(|error| Problem::new(error.to_string()))
    }

    /// Runs `operation` again with the password of the user if it cannot sign in.
    async fn signed_in<T>(
        &mut self,
        operation: impl AsyncFn(&Self, &Auth) -> Result<T, Problem>,
    ) -> Result<T, Problem> {
        let mut prompts = 0;
        loop {
            let auth = Auth {
                secret: self.secret.clone(),
            };
            let problem = match operation(&*self, &auth).await {
                Err(problem) if problem.is_sign_in() => problem,
                result => return result,
            };
            self.secret = None;
            // The account's password cannot help a key that its agent does not sign with.
            if prompts == PROMPTS || is_ssh_agent_signing_failure(&problem.message) {
                return Err(Problem {
                    is_final: true,
                    ..problem
                });
            }
            prompts += 1;
            self.secret = Some(self.ask().await?);
        }
    }

    async fn ask(&mut self) -> Result<String, Problem> {
        let host = self.host();
        say(&Event::Prompt {
            destination: self.target.alias.clone(),
            username: self.target.username.clone(),
            prompt: format!("Enter the SSH password or verification code for {host}."),
        });
        match self.answers.recv().await {
            Some(Answer {
                secret: Some(secret),
            }) => Ok(secret),
            Some(Answer { secret: None }) => Err(Problem {
                message: format!("SSH authentication cancelled for {host}."),
                is_final: true,
            }),
            // The input has ended, and with it this connection.
            None => std::future::pending().await,
        }
    }

    async fn launch(&self, auth: &Auth) -> Result<u16, Problem> {
        let mut arguments = remote_state_key(&self.target);
        if let Some(id) = &self.launcher_id {
            arguments.push(' ');
            arguments.push_str(id);
        }
        let options = RunSshCommandOptions {
            timeout_ms: Some(LAUNCH_TIMEOUT_MS),
            ..auth.options()
        };
        let script = scripts::launch(&self.runner);
        let output = self.run(scripts::login_shell(&arguments), script, options);
        let launched = read_json::<Launched>(&output.await?);
        launched
            .map(|launched| launched.remote_port)
            .ok_or_else(|| Problem::new("SSH launch returned unparseable output."))
    }

    async fn pair(&self, auth: &Auth) -> Result<String, Problem> {
        let options = RunSshCommandOptions {
            timeout_ms: Some(LAUNCH_TIMEOUT_MS),
            ..auth.options()
        };
        let script = scripts::pairing(&remote_state_key(&self.target), &self.runner);
        let output = self.run(scripts::login_shell(""), script, options).await?;
        read_json::<Pairing>(&output)
            .map(|pairing| pairing.credential)
            .filter(|credential| !credential.trim().is_empty())
            .ok_or_else(|| Problem::new("SSH pairing did not return a credential."))
    }

    /// The same one as before where it is free, so that the app's address stays.
    async fn free_port(&self) -> Result<u16, Problem> {
        let net = NetService::new();
        if let Some(port) = self.local_port.get()
            && net.can_listen_on_host(port, "127.0.0.1").await
        {
            return Ok(port);
        }
        let port = net.reserve_loopback_port(None).await;
        let port = port.map_err(|error| Problem::new(error.message))?;
        self.local_port.set(Some(port));
        Ok(port)
    }

    fn address(&self) -> String {
        let port = self.local_port.get().unwrap_or_default();
        format!("http://{}:{port}", Ipv4Addr::LOCALHOST)
    }

    async fn forward(&self, auth: &Auth, remote_port: u16) -> Result<Tunnel, Problem> {
        let problem = match self.open(auth, remote_port, None).await {
            Err(problem) if problem.is_sign_in() => problem,
            result => return result,
        };
        // A fresh login cannot answer a second factor such as Duo, but the user's signed-in
        // ControlMaster already has.
        let platform = host_process::platform();
        match find_live_control_path(&self.spawn, platform, &self.target).await {
            Some(path) => self.open(auth, remote_port, Some(path)).await,
            None => Err(problem),
        }
    }

    async fn open(
        &self,
        auth: &Auth,
        remote_port: u16,
        control_path: Option<String>,
    ) -> Result<Tunnel, Problem> {
        let port = self.free_port().await?;
        let is_shared = control_path.is_some();
        let batch_mode = if is_shared { "yes" } else { auth.batch_mode() };
        let mut arguments = base_ssh_args(&self.target, Some(batch_mode));
        let mut push = |more: &[&str]| arguments.extend(more.iter().map(|it| (*it).to_owned()));
        // The master's own GatewayPorts would otherwise decide the bind address.
        let forward = format!("127.0.0.1:{port}:127.0.0.1:{remote_port}");
        let host = build_ssh_host_spec(&self.target).map_err(Problem::new)?;
        push(&["-o", "ExitOnForwardFailure=yes", "-o", "ControlMaster=no"]);
        if let Some(control_path) = control_path {
            for argument in control_master_args(&control_path) {
                push(&[&argument]);
            }
            // A mux client with -N exits once the master takes the forward, so hold a session
            // open on stdin to keep a process whose exit means the tunnel is gone.
            push(&["-T", "-L", &forward, "--", &host]);
            push(&["sh -c 'exec cat >/dev/null'"]);
            *self.master_forward.borrow_mut() = Some(MasterForward {
                control_path,
                forward,
            });
        } else {
            push(&["-o", "ControlPath=none", "-o", "ControlPersist=no"]);
            push(&["-o", "ServerAliveInterval=15"]);
            push(&["-o", "ServerAliveCountMax=3"]);
            push(&["-n", "-N", "-L", &forward, "--", &host]);
        }
        let environment = build_ssh_child_environment(SshChildEnvironmentOptions {
            interactive_auth: Some(auth.secret.is_some()),
            auth_secret: auth.secret.clone().map(Some),
            ..SshChildEnvironmentOptions::default()
        })
        .map_err(|_| Problem::new("Failed to prepare SSH authentication helpers."))?;
        let input = if is_shared {
            Stdio::piped()
        } else {
            Stdio::null()
        };
        let mut child = ssh(&resolve_ssh_command(host_process::platform()), &arguments)
            .envs(environment)
            .stdin(input)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| Problem::new(format!("Could not start ssh: {error}")))?;
        let errors = child.stderr.take();
        let errors = tokio::spawn(async move {
            match errors {
                Some(errors) => read_tail(errors).await,
                None => String::new(),
            }
        });
        let mut tunnel = Tunnel {
            _input: child.stdin.take(),
            child,
            errors,
        };
        tokio::select! {
            problem = tunnel.ended(&self.target.alias) => return Err(problem),
            ready = self.wait_until_ready(port) => ready?,
        }
        Ok(tunnel)
    }

    async fn wait_until_ready(&self, port: u16) -> Result<(), Problem> {
        let net = NetService::new();
        let listens = async {
            while !net.has_listener_on_host(port, "127.0.0.1").await {
                sleep(LISTEN_PAUSE).await;
            }
        };
        timeout(CONNECT_TIMEOUT, listens).await.map_err(|_| {
            Problem::new(format!(
                "SSH connection to {} did not come up within {} seconds.",
                self.target.alias,
                CONNECT_TIMEOUT.as_secs()
            ))
        })?;
        let until = Instant::now() + READY_TIMEOUT;
        loop {
            let answer = self.client.get(self.address()).send().await;
            match answer.and_then(reqwest::Response::error_for_status) {
                Ok(_) => return Ok(()),
                Err(error) if Instant::now() >= until => {
                    return Err(Problem::new(format!(
                        "The server on {} did not answer: {}",
                        self.target.alias,
                        error.without_url()
                    )));
                }
                Err(_) => sleep(LISTEN_PAUSE).await,
            }
        }
    }

    /// Why the tunnel no longer leads to a server.
    async fn watch(&self, tunnel: &mut Tunnel) -> Problem {
        loop {
            tokio::select! {
                problem = tunnel.ended(&self.target.alias) => return problem,
                () = sleep(WATCH_PAUSE) => {}
            }
            // ssh closes the channel when nothing listens remotely; a server that gives no answer
            // is only slow.
            if let Err(error) = self.client.get(self.address()).send().await
                && !error.is_timeout()
            {
                return Problem::new(format!(
                    "The server on {} stopped answering.",
                    self.target.alias
                ));
            }
        }
    }

    async fn connect(&mut self, pair: bool) -> Result<(Tunnel, Option<String>), Problem> {
        let remote_port = self.signed_in(Self::launch).await?;
        let tunnel = self
            .signed_in(async |this: &Self, auth: &Auth| this.forward(auth, remote_port).await)
            .await?;
        let token = match pair {
            true => Some(self.signed_in(Self::pair).await?),
            false => None,
        };
        Ok((tunnel, token))
    }

    /// Keeps the connection until it cannot be had.
    async fn keep(&mut self, mut pair: bool) -> Problem {
        let mut wait = RETRY;
        loop {
            let problem = match self.connect(pair).await {
                Ok((mut tunnel, pairing_token)) => {
                    (pair, wait, self.was_ready) = (false, RETRY, true);
                    say(&Event::Ready {
                        address: self.address(),
                        pairing_token,
                        target: DesktopSshEnvironmentTarget {
                            port: self.wanted.port,
                            ..self.target.clone()
                        },
                    });
                    let problem = self.watch(&mut tunnel).await;
                    let _ = tunnel.child.kill().await;
                    problem
                }
                Err(problem) => problem,
            };
            self.close_master_forward().await;
            if pair || problem.is_final {
                return problem;
            }
            say(&Event::Lost {
                message: problem.message,
            });
            sleep(wait).await;
            wait = (wait * 2).min(RETRY_LONGEST);
        }
    }

    async fn close_master_forward(&self) {
        let Some(forward) = self.master_forward.take() else {
            return;
        };
        let mut arguments = control_master_args(&forward.control_path);
        let more = ["-O", "cancel", "-L", forward.forward.as_str()];
        arguments.extend(more.map(str::to_owned));
        let options = RunSshCommandOptions {
            pre_host_args: Some(arguments),
            ..RunSshCommandOptions::default()
        };
        let _ = run_ssh_command(
            &self.spawn,
            host_process::platform(),
            &self.target,
            &options,
        )
        .await;
    }

    /// Lets go of the other computer. Its script leaves a server alone that this app only found.
    async fn close(&self) {
        self.close_master_forward().await;
        if self.was_ready {
            let auth = Auth {
                secret: self.secret.clone(),
            };
            let key = remote_state_key(&self.target);
            let script = scripts::stop(&key, self.launcher_id.as_deref());
            let shell = vec!["sh".to_owned(), "-s".to_owned()];
            let _ = self.run(shell, script, auth.options()).await;
        }
    }
}

/// A launcher id is put into a command of the other computer, so only hex passes.
fn valid_launcher_id(id: String) -> Option<String> {
    let is_hex = |byte: u8| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f');
    (id.len() == 32 && id.bytes().all(is_hex)).then_some(id)
}

async fn prepare(
    start: Start,
    spawn: SpawnCommandFn,
    answers: mpsc::UnboundedReceiver<Answer>,
) -> Result<Connection, Problem> {
    let version = crate::without_node::facts::app_version().unwrap_or_default();
    let base = std::env::var(CLI_RELEASE_BASE_URL_ENV).ok();
    let base = cli_release_download_base_url("", base.as_deref());
    let runner = scripts::runner(&version, base.strip_suffix("/v").unwrap_or(&base));
    let runner =
        runner.ok_or_else(|| Problem::new(format!("'{version}' is not a released version.")))?;
    let wanted = start.target;
    let alias = match wanted.alias.trim() {
        "" => &wanted.hostname,
        _ => &wanted.alias,
    };
    let resolved = resolve_ssh_target(&spawn, host_process::platform(), alias).await;
    let resolved = resolved.map_err(|error| Problem::new(error.message))?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(PROBE_TIMEOUT)
        .build()
        .map_err(|error| Problem::new(error.to_string()))?;
    Ok(Connection {
        spawn,
        client,
        target: DesktopSshEnvironmentTarget {
            username: wanted.username.clone().or(resolved.username),
            port: wanted.port.or(resolved.port),
            ..resolved
        },
        wanted,
        launcher_id: start.launcher_id.and_then(valid_launcher_id),
        runner,
        answers,
        secret: None,
        local_port: Cell::new(None),
        master_forward: RefCell::new(None),
        was_ready: false,
    })
}

async fn serve(
    start: Start,
    answers: mpsc::UnboundedReceiver<Answer>,
    mut ended: oneshot::Receiver<()>,
) -> Option<Problem> {
    let pair = start.pair;
    let mut connection = tokio::select! {
        connection = prepare(start, spawner(), answers) => match connection {
            Ok(connection) => connection,
            Err(problem) => return Some(problem),
        },
        _ = &mut ended => return None,
    };
    let problem = tokio::select! {
        problem = connection.keep(pair) => Some(problem),
        _ = &mut ended => None,
    };
    let _ = timeout(CLOSE_TIMEOUT, connection.close()).await;
    problem
}

/// Returns the exit code.
pub fn run() -> i32 {
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    let (Ok(_), Ok(start)) = (read, serde_json::from_str::<Start>(&line)) else {
        return 2;
    };
    let (sender, answers) = mpsc::unbounded_channel();
    // Dropped with the input.
    let (is_open, ended) = oneshot::channel();
    let reader = std::thread::Builder::new()
        .name("app".to_owned())
        .spawn(move || {
            let _is_open = is_open;
            let lines = std::io::stdin().lines().map_while(Result::ok);
            for answer in lines.filter_map(|line| serde_json::from_str(&line).ok()) {
                if sender.send(answer).is_err() {
                    break;
                }
            }
        });
    let problem = match (reader, crate::runtime()) {
        (Ok(_), Ok(runtime)) => {
            let problem = runtime.block_on(serve(start, answers, ended));
            // A pipe that a program of ssh still holds must not keep this one.
            runtime.shutdown_background();
            problem
        }
        (Err(error), _) => Some(Problem::new(error.to_string())),
        (_, Err(error)) => Some(Problem::new(error.to_string())),
    };
    match problem {
        Some(Problem { message, .. }) => {
            say(&Event::Failed { message });
            1
        }
        None => 0,
    }
}

/// Whether ssh started this program to be told the password. Node ran that file in the old app.
pub fn is_askpass(argument: &str) -> bool {
    Path::new(argument)
        .file_name()
        .is_some_and(|name| name == ASKPASS_FILE)
}

/// Returns the exit code.
pub fn answer_askpass() -> i32 {
    let Ok(secret) = std::env::var(SECRET_VARIABLE) else {
        eprintln!("Ortres ssh-askpass invoked without {SECRET_VARIABLE}.");
        return 1;
    };
    println!("{secret}");
    0
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
