//! The programs of plugins whose runtime is a `sidecar`. A task of its own holds each one, so that
//! it is ended only through the handle that started it, and always with this server.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::io;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ortres_shared::host_process;
use reqwest::Url;
use tokio::io::AsyncReadExt as _;
use tokio::process::{Child, ChildStderr, Command};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::manifest::Program;

/// How long a program has to answer before the list goes on without it.
const READY_LIMIT: Duration = Duration::from_millis(2500);
const PROBE_LIMIT: Duration = Duration::from_millis(300);
const PROBE_PAUSE: Duration = Duration::from_millis(60);
/// Between SIGTERM and SIGKILL.
#[cfg(unix)]
const STOP_GRACE: Duration = Duration::from_secs(2);
/// For [`Programs::stop_now`].
const LAST_LIMIT: Duration = Duration::from_millis(500);
/// For what a program that ended wrote last. Another program can hold the pipe open.
const LAST_WORDS: Duration = Duration::from_millis(200);
const KEPT_ERROR_CHARS: usize = 2000;
/// As many characters as this can hold, whatever their length.
const KEPT_ERROR_BYTES: usize = KEPT_ERROR_CHARS * 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Ending {
    No,
    Asked,
    Forced,
}

#[derive(Clone)]
pub struct Running {
    port: u16,
    ending: watch::Sender<Ending>,
    /// Closes once the program is gone.
    held: watch::Receiver<()>,
}

impl Running {
    fn is_gone(&self) -> bool {
        self.held.has_changed().is_err()
    }

    pub async fn gone(mut self) {
        while self.held.changed().await.is_ok() {}
    }
}

#[derive(Default)]
struct State {
    closed: bool,
    /// By the id of the plugin.
    running: HashMap<String, Running>,
    errors: HashMap<String, String>,
    /// Asked to end, and maybe not gone yet.
    leaving: Vec<Running>,
}

impl State {
    fn end(&mut self, program: Running, ending: Ending) {
        program.ending.send_replace(ending);
        self.leaving.retain(|leaving| !leaving.is_gone());
        self.leaving.push(program);
    }

    fn end_all(&mut self, ending: Ending) {
        let running: Vec<_> = self.running.drain().map(|(_, program)| program).collect();
        for program in running {
            self.end(program, ending);
        }
    }
}

pub struct Programs {
    state: Arc<Mutex<State>>,
    /// Only for the programs, which listen on this machine.
    pub client: reqwest::Client,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Programs {
    pub fn new() -> reqwest::Result<Self> {
        let redirects = reqwest::redirect::Policy::limited(20);
        let client = reqwest::Client::builder().no_proxy().redirect(redirects);
        Ok(Self {
            state: Arc::default(),
            client: client.build()?,
        })
    }

    pub fn port(&self, id: &str) -> Option<u16> {
        lock(&self.state)
            .running
            .get(id)
            .map(|program| program.port)
    }

    /// Why the program of a plugin did not start or did not last.
    pub fn error(&self, id: &str) -> Option<String> {
        lock(&self.state).errors.get(id).cloned()
    }

    pub fn forget_errors(&self) {
        lock(&self.state).errors.clear();
    }

    /// The port of the plugin's program, which this starts and waits for unless it runs.
    pub async fn ensure_running(&self, id: &str, program: &Program, root: &Path) -> Option<u16> {
        let started = {
            let mut state = lock(&self.state);
            if let Some(running) = state.running.get(id) {
                return Some(running.port);
            }
            if state.closed {
                return None;
            }
            state.errors.remove(id);
            match self.start(id, program, root) {
                Ok(running) => {
                    state.running.insert(id.to_owned(), running.clone());
                    running
                }
                Err(error) => {
                    state.errors.insert(id.to_owned(), error);
                    return None;
                }
            }
        };
        let health = program.health_path.as_deref().unwrap_or("/");
        self.until_it_answers(started, health).await;
        self.port(id)
    }

    fn start(&self, id: &str, program: &Program, root: &Path) -> Result<Running, String> {
        let port = free_port().map_err(|error| error.to_string())?;
        let environment = host_process::environment();
        let environment = environment
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)));
        let mut command = Command::new(program_path(&program.command, root));
        command
            .args(&program.args)
            .current_dir(root)
            .env_clear()
            .envs(environment)
            .envs(&program.env)
            .env("PORT", port.to_string())
            .env("M3_PLUGIN_PORT", port.to_string())
            .env("M3_PLUGIN_ID", id)
            .env("M3_PLUGIN_DIR", root)
            .stdin(Stdio::null())
            // Node pipes it and never reads it, which holds up a program that writes much.
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        without_window(&mut command);
        let child = command
            .spawn()
            .map_err(|error| spawn_failure(&program.command, &error))?;
        let (ending, asked) = watch::channel(Ending::No);
        let (holding, held) = watch::channel(());
        let state = Arc::clone(&self.state);
        tokio::spawn(hold(child, asked, id.to_owned(), state, holding));
        Ok(Running { port, ending, held })
    }

    /// Also returns when the program ends, or after a while.
    async fn until_it_answers(&self, program: Running, health: &str) {
        let url = format!("http://127.0.0.1:{}{health}", program.port);
        // What does not start with a slash could name another host.
        let url = Url::parse(&url).ok().filter(|_| health.starts_with('/'));
        let answered = async {
            loop {
                if let Some(url) = &url {
                    let asked = self.client.get(url.clone()).timeout(PROBE_LIMIT).send();
                    if asked.await.is_ok_and(|it| it.status().as_u16() < 500) {
                        return;
                    }
                }
                tokio::time::sleep(PROBE_PAUSE).await;
            }
        };
        tokio::select! {
            () = answered => {}
            () = program.gone() => {}
            () = tokio::time::sleep(READY_LIMIT) => {}
        }
    }

    /// Asks the program of a plugin to end; what it returns tells when it has.
    pub fn stop(&self, id: &str) -> Option<Running> {
        let mut state = lock(&self.state);
        let program = state.running.remove(id)?;
        state.end(program.clone(), Ending::Asked);
        Some(program)
    }

    pub fn stop_all(&self) {
        lock(&self.state).end_all(Ending::Asked);
    }

    /// Asks every program to end, and starts no other from now on.
    pub fn begin_stop(&self) {
        let mut state = lock(&self.state);
        state.closed = true;
        state.end_all(Ending::Asked);
    }

    pub async fn close(&self) {
        self.begin_stop();
        let leaving = lock(&self.state).leaving.clone();
        futures::future::join_all(leaving.into_iter().map(Running::gone)).await;
    }

    /// Without the time that a program is given to end by itself.
    pub async fn stop_now(&self) {
        self.begin_stop();
        let leaving = lock(&self.state).leaving.clone();
        for program in &leaving {
            program.ending.send_replace(Ending::Forced);
        }
        let gone = futures::future::join_all(leaving.into_iter().map(Running::gone));
        let _ = tokio::time::timeout(LAST_LIMIT, gone).await;
    }
}

/// Holds a program until it is gone. `_holding` closes after everything else here is done.
async fn hold(
    mut child: Child,
    mut asked: watch::Receiver<Ending>,
    id: String,
    state: Arc<Mutex<State>>,
    _holding: watch::Sender<()>,
) {
    let (words, reading) = last_words(child.stderr.take());
    let status = tokio::select! {
        status = child.wait() => Some(status),
        () = until(&mut asked, Ending::Asked) => None,
    };
    let Some(status) = status else {
        end(&mut child, &mut asked).await;
        return;
    };
    let _ = tokio::time::timeout(LAST_WORDS, reading).await;
    let mut state = lock(&state);
    // Whoever asks it to end takes it out, and another may have its place by now.
    if *asked.borrow() != Ending::No {
        return;
    }
    state.running.remove(&id);
    if let Some(code) = status.ok().and_then(|status| status.code())
        && code != 0
    {
        let words = kept_text(&lock(&words));
        let error = if words.is_empty() {
            format!("Sidecar exited with code {code}")
        } else {
            words
        };
        state.errors.insert(id, error);
    }
}

async fn until(asked: &mut watch::Receiver<Ending>, least: Ending) {
    let nobody_asks = asked.wait_for(|ending| *ending >= least).await.is_err();
    if nobody_asks {
        std::future::pending::<()>().await;
    }
}

/// SIGTERM, then SIGKILL; Windows has only the latter.
#[cfg(unix)]
async fn end(child: &mut Child, asked: &mut watch::Receiver<Ending>) {
    let pid = child.id().and_then(|pid| i32::try_from(pid).ok());
    if let Some(pid) = pid.and_then(rustix::process::Pid::from_raw)
        && rustix::process::kill_process(pid, rustix::process::Signal::TERM).is_ok()
    {
        tokio::select! {
            _ = child.wait() => return,
            () = tokio::time::sleep(STOP_GRACE) => {}
            () = until(asked, Ending::Forced) => {}
        }
    }
    let _ = child.kill().await;
}

#[cfg(windows)]
async fn end(child: &mut Child, _asked: &mut watch::Receiver<Ending>) {
    let _ = child.kill().await;
}

type Words = Arc<Mutex<VecDeque<u8>>>;

/// The end of what the program writes to stderr, as a task reads it.
fn last_words(stderr: Option<ChildStderr>) -> (Words, JoinHandle<()>) {
    let words = Words::default();
    let kept = Arc::clone(&words);
    let reading = tokio::spawn(async move {
        let Some(mut stderr) = stderr else {
            return;
        };
        let mut buffer = [0; 1024];
        while let Ok(count @ 1..) = stderr.read(&mut buffer).await {
            let mut kept = lock(&kept);
            kept.extend(&buffer[..count]);
            let extra = kept.len().saturating_sub(KEPT_ERROR_BYTES);
            kept.drain(..extra);
        }
    });
    (words, reading)
}

fn kept_text(words: &VecDeque<u8>) -> String {
    let words: Vec<u8> = words.iter().copied().collect();
    let text = String::from_utf8_lossy(&words);
    let extra = text.chars().count().saturating_sub(KEPT_ERROR_CHARS);
    let text: String = text.chars().skip(extra).collect();
    text.trim().to_owned()
}

/// Free when this returns: the program binds it itself.
fn free_port() -> io::Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// `child_process.spawn` reads a path from the folder the program runs in, and on Windows looks
/// there for a bare name too, before `PATH`. `Command` starts from this server's own folder.
fn program_path(command: &str, root: &Path) -> PathBuf {
    let given = Path::new(command);
    let is_bare = given.file_name() == Some(OsStr::new(command));
    if !is_bare {
        return root.join(given);
    }
    if cfg!(windows) {
        let exact = given.extension().map(|_| "");
        let names = exact.into_iter().chain([".com", ".exe"]);
        let mut found = names.map(|end| root.join(format!("{command}{end}")));
        if let Some(found) = found.find(|path| path.is_file()) {
            return found;
        }
    }
    given.to_owned()
}

/// The message of Node's `error` event.
pub fn spawn_failure(command: &str, error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => format!("spawn {command} ENOENT"),
        io::ErrorKind::PermissionDenied => format!("spawn {command} EACCES"),
        _ => format!("spawn {command}: {error}"),
    }
}

/// A server without a console would open one for each program.
pub fn without_window(command: &mut Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}
