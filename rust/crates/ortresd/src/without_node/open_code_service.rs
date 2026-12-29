//! `Service` of `@opencode/client` 2.0.28 (`dist/effect/service.js`), as far as
//! `replaceOutdatedService` uses it: finding, stopping and starting the user's OpenCode service.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use ortres_provider::provider_opencode::server_v2_open_code2_service::{
    OpenCodeService, ServiceFuture,
};
use ortres_shared::host_process;
use reqwest::{RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value, json};
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, Signal, System};
use tokio::io::AsyncReadExt as _;
use tokio::time::{Instant, sleep, timeout};

use crate::owned_tables::now_millis;
use crate::process::new_session::NEW_SESSION_ARGUMENT;

const POLL_INTERVAL: Duration = Duration::from_millis(25);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const SPAWN_DELAY: Duration = Duration::from_secs(5);
const MAX_SPAWN_DELAY: Duration = Duration::from_secs(30);
const START_TIMEOUT: Duration = Duration::from_secs(120);
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(50);
const STOP_POLL_ATTEMPTS: usize = 100;
const MAX_CONTENDERS: usize = 2;
const MAX_STDERR_BYTES: usize = 8 * 1024;
/// `Date.now() + 30000` for a service that had no terminals to hand over.
const NO_HANDOFF_TTL_MS: i64 = 30_000;

#[derive(Clone)]
pub struct LiveOpenCodeService {
    http: reqwest::Client,
    /// What starts a program in a session of its own; Windows needs nothing for it.
    launcher: Vec<String>,
}

impl LiveOpenCodeService {
    /// `http` must use no proxy: the registration's password goes with the requests.
    pub fn new(http: reqwest::Client) -> Self {
        let launcher = if cfg!(unix) {
            vec![
                host_process::executable_path(),
                NEW_SESSION_ARGUMENT.to_owned(),
            ]
        } else {
            Vec::new()
        };
        Self { http, launcher }
    }
}

/// The registration that the service writes. No `Debug`: it holds the password.
#[derive(Clone, Deserialize)]
struct Info {
    id: Option<String>,
    version: Option<String>,
    url: String,
    pid: u32,
    password: Option<String>,
}

impl Info {
    async fn read(file: &str) -> Option<Self> {
        let text = tokio::fs::read(file).await.ok()?;
        let info: Self = serde_json::from_slice(&text).ok()?;
        (info.pid > 0).then_some(info)
    }

    async fn is_registered(&self, file: &str) -> bool {
        let current = Self::read(file).await;
        current.is_some_and(|current| current.is_same(self))
    }

    fn is_same(&self, other: &Self) -> bool {
        (&self.id, &self.version, &self.url, self.pid)
            == (&other.id, &other.version, &other.url, other.pid)
    }

    fn source(&self) -> Source {
        Source {
            id: self.id.clone(),
            pid: self.pid.into(),
            url: self.url.clone(),
        }
    }

    fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        match &self.password {
            Some(password) => request.basic_auth("opencode", Some(password)),
            None => request,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Ready,
    Waiting,
    Failed,
    /// It has no `/api/info`, so it is older than this protocol.
    Incompatible,
}

enum Probe {
    Answered(State, Option<String>),
    /// Something else answered, or nothing did.
    Unknown,
    TimedOut,
}

#[derive(Deserialize)]
struct ServerInfo {
    version: String,
    pid: u32,
}

impl LiveOpenCodeService {
    async fn probe(&self, info: &Info) -> Probe {
        let asked = async {
            let url = Url::parse(&info.url).ok()?.join("/api/info").ok()?;
            let response = info.authorize(self.http.get(url)).send().await.ok()?;
            let status = response.status();
            if status == StatusCode::NOT_FOUND {
                return Some((State::Incompatible, info.version.clone()));
            }
            let server: ServerInfo = response.json().await.ok()?;
            let expected = info.version.as_ref();
            let is_it = server.pid == info.pid
                && expected.is_none_or(|expected| *expected == server.version);
            let state = match status {
                status if status.is_success() => State::Ready,
                StatusCode::INTERNAL_SERVER_ERROR => State::Failed,
                _ => State::Waiting,
            };
            is_it.then_some((state, Some(server.version)))
        };
        match timeout(REQUEST_TIMEOUT, asked).await {
            Ok(Some((state, version))) => Probe::Answered(state, version),
            Ok(None) => Probe::Unknown,
            Err(_) => Probe::TimedOut,
        }
    }

    async fn find(&self, file: &str, wanted: Option<&String>) -> Option<String> {
        let info = Info::read(file).await?;
        let Probe::Answered(State::Ready, version) = self.probe(&info).await else {
            return None;
        };
        let matches = wanted.is_none() || version.as_ref() == wanted;
        matches.then_some(info.url)
    }

    async fn end(&self, file: &str) -> Result<(), String> {
        let info = Info::read(file).await;
        let Some(info) = info else {
            clear_handoff(file).await;
            return Ok(());
        };
        self.prepare_handoff(file, &info).await;
        terminate(file, &info).await
    }

    /// `PtyHandoff.prepare`: asks the service for the ticket with which the next one takes over
    /// its persistent terminals.
    async fn prepare_handoff(&self, file: &str, info: &Info) {
        if has_handoff_of(file, info).await {
            return;
        }
        let handoff = match self.ask_handoff(info).await {
            Some(handoff) => handoff,
            None => {
                if has_handoff_of(file, info).await {
                    return;
                }
                tracing::warn!(
                    "OpenCode's service cannot hand over its persistent terminals; they end with it."
                );
                let _ = self.post(info, "shutdown").await;
                Value::Null
            }
        };
        let expires_at = match handoff.get("expiresAt") {
            Some(Value::Number(expires_at)) => expires_at.clone(),
            _ => Number::from(now_millis() + NO_HANDOFF_TTL_MS),
        };
        let record = Handoff {
            source: info.source(),
            handoff,
            expires_at,
        };
        let file = PathBuf::from(file);
        let published = tokio::task::spawn_blocking(move || record.publish(&file)).await;
        if !matches!(published, Ok(Ok(()))) {
            tracing::warn!("The handover of OpenCode's persistent terminals was not saved.");
        }
    }

    async fn ask_handoff(&self, info: &Info) -> Option<Value> {
        let answered = async {
            let response = self.post(info, "handoff").await?;
            (response.status() == StatusCode::OK).then_some(())?;
            response.json::<Value>().await.ok()
        };
        let mut body = timeout(REQUEST_TIMEOUT, answered).await.ok()??;
        let handoff = body.get_mut("handoff")?.take();
        let usable = handoff.is_null()
            || (is_handoff(&handoff) && !has_expired(handoff["expiresAt"].as_f64()));
        usable.then_some(handoff)
    }

    async fn post(&self, info: &Info, operation: &str) -> Option<reqwest::Response> {
        let path = format!("/api/experimental/persistent-pty/{operation}");
        let url = Url::parse(&info.url).ok()?.join(&path).ok()?;
        let sent = info.authorize(self.http.post(url)).timeout(REQUEST_TIMEOUT);
        sent.send().await.ok()
    }

    async fn start(
        &self,
        file: &str,
        command: &[String],
        env: &HashMap<String, Option<String>>,
    ) -> Result<(), String> {
        let mut pool = Pool::default();
        let started = timeout(START_TIMEOUT, self.wait_for(file, command, env, &mut pool)).await;
        for contender in &pool.contenders {
            contender.lock().released = true;
        }
        started.unwrap_or_else(|_| {
            let failure = pool.failure.take();
            Err(failure.unwrap_or_else(|| {
                "Timed out waiting for the background service to start".to_owned()
            }))
        })
    }

    async fn wait_for(
        &self,
        file: &str,
        command: &[String],
        env: &HashMap<String, Option<String>>,
        pool: &mut Pool,
    ) -> Result<(), String> {
        let mut unresponsive: Option<(Info, usize)> = None;
        loop {
            let info = Info::read(file).await;
            let probed = match &info {
                Some(info) => self.probe(info).await,
                None => Probe::Unknown,
            };
            unresponsive = match (&info, &probed) {
                (Some(info), Probe::TimedOut) => {
                    let before = unresponsive.filter(|(before, _)| before.is_same(info));
                    Some((info.clone(), before.map_or(1, |(_, count)| count + 1)))
                }
                _ => None,
            };
            if let Some((info, 3..)) = &unresponsive {
                tracing::warn!("OpenCode's service does not answer; its terminals end with it.");
                clear_handoff(file).await;
                terminate(file, info).await?;
                pool.replace(info.pid);
                unresponsive = None;
            }
            if let (Some(info), Probe::Answered(state, _)) = (&info, probed) {
                pool.spawn_delay = SPAWN_DELAY;
                match state {
                    State::Ready => {
                        complete_handoff(file, info).await;
                        return Ok(());
                    }
                    State::Failed => return Err("Background service failed to start".to_owned()),
                    State::Incompatible => {
                        return Err("Background service uses an incompatible health protocol. \
                             Update this client or explicitly restart the service."
                            .to_owned());
                    }
                    State::Waiting => {}
                }
            } else {
                pool.reap()?;
                if pool.should_recruit(info.is_some()) {
                    let contender = self.contend(file, command, env).await?;
                    pool.contenders.push(contender);
                    pool.last_spawn = Some(Instant::now());
                }
            }
            sleep(POLL_INTERVAL).await;
        }
    }

    /// `spawnServiceContender`: a process that outlives this one.
    async fn contend(
        &self,
        file: &str,
        command: &[String],
        env: &HashMap<String, Option<String>>,
    ) -> Result<Contender, String> {
        let argv: Vec<&String> = self.launcher.iter().chain(command).collect();
        let (program, args) = argv.split_first().ok_or("Missing service command")?;
        let mut process = tokio::process::Command::new(program);
        process
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            process.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        for (name, value) in env {
            match value {
                Some(value) => process.env(name, value),
                None => process.env_remove(name),
            };
        }
        match handoff_for_next(file).await {
            Some(handoff) => process.env("OPENCODE_PTY_HANDOFF", handoff.to_string()),
            None => process.env_remove("OPENCODE_PTY_HANDOFF"),
        };
        let mut child = process
            .spawn()
            .map_err(|error| format!("Failed to start server: {error}"))?;
        let contender = Contender {
            pid: child.id(),
            output: Arc::default(),
        };
        let output = Arc::clone(&contender.output);
        // Its error output is read for as long as it runs, so that it never blocks on it.
        tokio::spawn(async move {
            if let Some(mut stderr) = child.stderr.take() {
                let mut chunk = vec![0; MAX_STDERR_BYTES];
                while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
                    lock(&output).keep(&chunk[..read]);
                }
            }
            let ended = child.wait().await;
            lock(&output).ended = Some(ended.ok());
        });
        Ok(contender)
    }
}

impl OpenCodeService for LiveOpenCodeService {
    fn discover(&self, file: String, version: Option<String>) -> ServiceFuture<Option<String>> {
        let service = self.clone();
        async move { service.find(&file, version.as_ref()).await }.boxed()
    }

    fn stop(&self, file: String) -> ServiceFuture<Result<(), String>> {
        let service = self.clone();
        async move { service.end(&file).await }.boxed()
    }

    fn ensure(
        &self,
        file: String,
        command: Vec<String>,
        env: HashMap<String, Option<String>>,
    ) -> ServiceFuture<Result<(), String>> {
        let service = self.clone();
        async move { service.start(&file, &command, &env).await }.boxed()
    }
}

#[derive(Default)]
struct Output {
    stderr: Vec<u8>,
    /// Nobody asks for the error output any more.
    released: bool,
    /// `Some(None)` when the exit could not be read.
    ended: Option<Option<ExitStatus>>,
}

impl Output {
    fn keep(&mut self, chunk: &[u8]) {
        if self.released {
            self.stderr = Vec::new();
            return;
        }
        self.stderr.extend_from_slice(chunk);
        let excess = self.stderr.len().saturating_sub(MAX_STDERR_BYTES);
        self.stderr.drain(..excess);
    }
}

fn lock(output: &Mutex<Output>) -> MutexGuard<'_, Output> {
    output.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Contender {
    pid: Option<u32>,
    output: Arc<Mutex<Output>>,
}

impl Contender {
    fn lock(&self) -> MutexGuard<'_, Output> {
        lock(&self.output)
    }

    fn has_ended(&self) -> bool {
        self.lock().ended.is_some()
    }

    /// `None` while it runs, and for one that gave way to another.
    fn failure(&self) -> Option<String> {
        let output = self.lock();
        let ended = output.ended?.filter(|ended| !ended.success())?;
        let message = match ended.code() {
            Some(code) => format!("Server process exited with code {code}"),
            None => format!("Server process terminated: {ended}"),
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        Some(match stderr.trim() {
            "" => message,
            stderr => format!("{message}\n{stderr}"),
        })
    }
}

/// `contenderPool`: several may start at once, and the service lets one of them win.
struct Pool {
    contenders: Vec<Contender>,
    failure: Option<String>,
    spawn_delay: Duration,
    last_spawn: Option<Instant>,
}

impl Default for Pool {
    fn default() -> Self {
        Self {
            contenders: Vec::new(),
            failure: None,
            spawn_delay: SPAWN_DELAY,
            last_spawn: None,
        }
    }
}

impl Pool {
    /// `evict` and `recruitNow`: the service that ran as `pid` was ended.
    fn replace(&mut self, pid: u32) {
        self.contenders
            .retain(|contender| contender.pid != Some(pid) && !contender.has_ended());
        self.failure = None;
        self.last_spawn = Instant::now().checked_sub(self.spawn_delay);
    }

    fn reap(&mut self) -> Result<(), String> {
        let ended = self
            .contenders
            .extract_if(.., |contender| contender.has_ended());
        let ended: Vec<Contender> = ended.collect();
        if self.failure.is_none() {
            self.failure = ended.iter().find_map(Contender::failure);
        }
        let gave_way = |contender: &Contender| {
            let ended = contender.lock().ended;
            ended.flatten().is_some_and(|ended| ended.success())
        };
        if ended.iter().any(gave_way) {
            self.spawn_delay = (self.spawn_delay * 2).min(MAX_SPAWN_DELAY);
        }
        match &self.failure {
            Some(failure) if self.contenders.is_empty() => Err(failure.clone()),
            _ => Ok(()),
        }
    }

    fn should_recruit(&mut self, is_registered: bool) -> bool {
        if self.last_spawn.is_none() && is_registered {
            self.last_spawn = Some(Instant::now());
        }
        self.failure.is_none()
            && self.contenders.len() < MAX_CONTENDERS
            && self
                .last_spawn
                .is_none_or(|last| last.elapsed() >= self.spawn_delay)
    }
}

fn look_up(pid: u32) -> System {
    let mut system = System::new();
    let pids = [Pid::from_u32(pid)];
    let nothing = ProcessRefreshKind::nothing();
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&pids), true, nothing);
    system
}

async fn has_stopped(pid: u32) -> bool {
    for attempt in 0..=STOP_POLL_ATTEMPTS {
        if attempt > 0 {
            sleep(STOP_POLL_INTERVAL).await;
        }
        let system = look_up(pid);
        let process = system.process(Pid::from_u32(pid));
        // In a container nobody may collect a zombie.
        if process.is_none_or(|process| process.status() == ProcessStatus::Zombie) {
            return true;
        }
    }
    false
}

/// Ends the registered process and removes its registration, unless another has taken its place.
async fn terminate(file: &str, info: &Info) -> Result<(), String> {
    if !info.is_registered(file).await {
        return Ok(());
    }
    let pid = info.pid;
    if pid == 1 || pid == std::process::id() {
        return Err(format!("Process {pid} is no OpenCode service"));
    }
    let signal = |signal| {
        if let Some(process) = look_up(pid).process(Pid::from_u32(pid))
            && process.kill_with(signal).is_none()
        {
            // Windows has only this one, as Node's `process.kill` there.
            let _ = process.kill();
        }
    };
    signal(Signal::Term);
    if !has_stopped(pid).await {
        signal(Signal::Kill);
        if !has_stopped(pid).await {
            return Err(format!("Server process {pid} is still running"));
        }
    }
    if info.is_registered(file).await {
        let _ = tokio::fs::remove_file(file).await;
    }
    Ok(())
}

#[derive(PartialEq, Serialize, Deserialize)]
struct Source {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    pid: Number,
    url: String,
}

/// The file beside the registration that carries the ticket to the next service. No `Debug`.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Handoff {
    source: Source,
    handoff: Value,
    expires_at: Number,
}

fn handoff_file(file: &str) -> String {
    format!("{file}.pty-handoff")
}

fn is_handoff(value: &Value) -> bool {
    ["directory", "instanceID", "ticket"]
        .iter()
        .all(|name| value[name].is_string())
        && value["expiresAt"].is_number()
}

fn has_expired(expires_at: Option<f64>) -> bool {
    expires_at.is_none_or(|expires_at| expires_at <= now_millis() as f64)
}

impl Handoff {
    /// One that still holds.
    async fn read(file: &str) -> Option<Self> {
        let record = Self::read_any(file).await?;
        (!has_expired(record.expires_at.as_f64())).then_some(record)
    }

    async fn read_any(file: &str) -> Option<Self> {
        let text = tokio::fs::read(handoff_file(file)).await.ok()?;
        let record: Self = serde_json::from_slice(&text).ok()?;
        (record.handoff.is_null() || is_handoff(&record.handoff)).then_some(record)
    }

    fn publish(&self, file: &Path) -> std::io::Result<()> {
        let target = handoff_file(&file.to_string_lossy());
        let temporary = format!("{target}.{}.tmp", uuid::Uuid::new_v4());
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let written = options
            .open(&temporary)
            .and_then(|mut file| file.write_all(json!(self).to_string().as_bytes()))
            .and_then(|()| std::fs::rename(&temporary, target));
        if written.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        written
    }
}

async fn has_handoff_of(file: &str, info: &Info) -> bool {
    let record = Handoff::read(file).await;
    record.is_some_and(|record| record.source == info.source())
}

/// `PtyHandoff.environment`: what the next service gets, unless the file is of another one.
async fn handoff_for_next(file: &str) -> Option<Value> {
    let record = Handoff::read(file).await?;
    let current = tokio::fs::read(file).await.ok();
    let current = current.and_then(|text| serde_json::from_slice::<Value>(&text).ok());
    let is_its = current.is_none_or(|current| {
        serde_json::from_value(current).is_ok_and(|current: Source| current == record.source)
    });
    (is_its && !record.handoff.is_null()).then_some(record.handoff)
}

/// `PtyHandoff.complete`: the terminals now belong to another service.
async fn complete_handoff(file: &str, info: &Info) {
    let record = Handoff::read_any(file).await;
    if record.is_some_and(|record| record.source != info.source()) {
        clear_handoff(file).await;
    }
}

async fn clear_handoff(file: &str) {
    let _ = tokio::fs::remove_file(handoff_file(file)).await;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "open_code_service_tests.rs"]
mod tests;
