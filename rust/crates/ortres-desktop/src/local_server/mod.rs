//! The server this app starts for itself: the packaged Node server with ortresd in front, or
//! ortresd alone.
//!
//! A second process, the keeper ([`keep`]), starts and stops the servers. It ends them when its
//! stdin closes, which the system does for an app that crashed, so no server stays behind without
//! an owner. Secrets only travel on that pipe and the servers' own.

mod child;
mod home;
mod keeper;
mod log;
mod protocol;
mod sign_in;

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

pub use home::{Home, HomeError};
pub use keeper::keep;

use crate::update::quiet;
use protocol::{Event, Secrets, Start};

/// The launcher's argument that makes it a keeper.
pub const KEEP_ARGUMENT: &str = "--keep-server";
/// The keeper gives a server five seconds to end and five more once it is killed; it goes on by
/// itself if that is not enough.
const STOP_TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(50);
/// A token the server keeps refusing must not become a loop.
const RENEWAL_INTERVAL: Duration = Duration::from_secs(30);

fn executable(folder: &Path, name: &str) -> PathBuf {
    folder.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// The programs of one version, as `scripts/lib/native-package.ts` lays them out.
#[derive(Clone, Debug)]
pub struct Programs(PathBuf);

impl Programs {
    /// `None` for a program without servers beside it, such as a development build.
    pub fn beside(program: &Path) -> Option<Self> {
        let programs = Self(program.parent()?.to_owned());
        (programs.keeper().is_file()
            && (programs.ortresd().is_file() || programs.node_server().is_file()))
        .then_some(programs)
    }

    /// `false` in a package without the Node server, where ortresd runs alone.
    pub fn have_node(&self) -> bool {
        self.node_server().is_file()
    }

    fn keeper(&self) -> PathBuf {
        executable(&self.0, "ortres-launcher")
    }

    fn ortresd(&self) -> PathBuf {
        executable(&self.0.join("ortresd"), "ortresd")
    }

    fn ortresd_version(&self) -> PathBuf {
        self.0.join("ortresd/ortresd-version.json")
    }

    fn node_server(&self) -> PathBuf {
        executable(&self.0.join("server"), "t3")
    }

    fn web_app(&self) -> PathBuf {
        self.0.join("server/client")
    }

    fn agent_host(&self) -> PathBuf {
        executable(&self.0.join("agent-host"), "m3-agent-host")
    }

    fn mcp_bridge(&self) -> PathBuf {
        executable(&self.0.join("acp-mcp-bridge"), "t3-acp-mcp-bridge")
    }
}

/// What to start, once the first window is there.
#[derive(Clone, Debug)]
pub struct Plan {
    pub programs: Programs,
    pub home: Home,
    /// ortresd alone instead of behind it a Node server.
    pub without_node: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Status {
    Starting,
    /// The server is still copying or checking its data before it is ready.
    Progress(String),
    /// It runs and this app has a session there.
    Ready {
        address: String,
        token: String,
    },
    Failed(String),
}

struct Shared {
    status: Mutex<Status>,
    /// Why the last page did not open in the browser.
    page_error: Mutex<Option<String>>,
    changed: Box<dyn Fn() + Send + Sync>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn set(&self, status: Status) {
        *lock(&self.status) = status;
        (self.changed)();
    }

    fn sign_in(&self, address: String, secrets: &Secrets) {
        self.set(match sign_in::sign_in(&address, &secrets.bootstrap) {
            Ok(token) => Status::Ready { address, token },
            Err(error) => Status::Failed(error.to_string()),
        });
    }
}

/// Dropping it stops the servers and waits for them.
pub struct LocalServer {
    keeper: Child,
    owner: Option<ChildStdin>,
    secrets: Secrets,
    shared: Arc<Shared>,
    renewed: Option<Instant>,
    without_node: bool,
}

impl LocalServer {
    /// `changed` runs on another thread whenever [`Self::status`] has a new answer.
    pub fn start(plan: &Plan, changed: impl Fn() + Send + Sync + 'static) -> std::io::Result<Self> {
        let mut keeper = quiet(plan.programs.keeper())
            .arg(KEEP_ARGUMENT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let secrets = Secrets::new();
        let (owner, events) = (keeper.stdin.take(), keeper.stdout.take());
        // From here on dropping it ends the keeper.
        let mut server = Self {
            keeper,
            owner,
            secrets: secrets.clone(),
            shared: Arc::new(Shared {
                status: Mutex::new(Status::Starting),
                page_error: Mutex::default(),
                changed: Box::new(changed),
            }),
            renewed: None,
            without_node: plan.without_node,
        };
        let (Some(owner), Some(events)) = (&mut server.owner, events) else {
            return Err(std::io::Error::other("the keeper has no pipes"));
        };
        let start = Start {
            folder: plan.programs.0.clone(),
            home: plan.home.folder().to_owned(),
            without_node: plan.without_node,
            secrets: secrets.clone(),
        };
        let mut line = serde_json::to_string(&start)?;
        line.push('\n');
        owner.write_all(line.as_bytes())?;
        owner.flush()?;
        let shared = Arc::clone(&server.shared);
        std::thread::Builder::new()
            .name("local server".to_owned())
            .spawn(move || follow(events, &secrets, &shared))?;
        Ok(server)
    }

    pub fn status(&self) -> Status {
        lock(&self.shared.status).clone()
    }

    /// Signs in once more after the server has refused the session.
    pub fn renew(&mut self) {
        if self
            .renewed
            .is_some_and(|renewed| renewed.elapsed() < RENEWAL_INTERVAL)
        {
            return;
        }
        let Status::Ready { address, .. } = self.status() else {
            return;
        };
        self.renewed = Some(Instant::now());
        let (secrets, shared) = (self.secrets.clone(), Arc::clone(&self.shared));
        let renewal = std::thread::Builder::new()
            .name("sign-in".to_owned())
            .spawn(move || shared.sign_in(address, &secrets));
        if let Err(error) = renewal {
            eprintln!("Could not sign in again: {error}");
        }
    }

    /// Runs `open` on another thread with the server's address and what signs a browser in there.
    /// `false` when this server signs no browser in.
    pub fn open_page(
        &self,
        open: impl FnOnce(&str, Option<&str>) -> Result<(), String> + Send + 'static,
    ) -> bool {
        let Status::Ready { address, token } = self.status() else {
            return false;
        };
        if !self.without_node {
            return false;
        }
        let shared = Arc::clone(&self.shared);
        std::thread::Builder::new()
            .name("open page".to_owned())
            .spawn(move || {
                // Without one the page still opens, and asks to pair.
                let credential = sign_in::browser_credential(&address, &token)
                    .inspect_err(|error| eprintln!("Could not sign the browser in: {error}"))
                    .ok();
                if let Err(error) = open(&address, credential.as_deref()) {
                    *lock(&shared.page_error) = Some(error);
                    (shared.changed)();
                }
            })
            .is_ok()
    }

    pub fn take_page_error(&self) -> Option<String> {
        lock(&self.shared.page_error).take()
    }

    /// The keeper's process.
    pub fn keeper_id(&self) -> u32 {
        self.keeper.id()
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        drop(self.owner.take());
        let deadline = Instant::now() + STOP_TIMEOUT;
        while matches!(self.keeper.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(POLL);
        }
    }
}

fn follow(events: ChildStdout, secrets: &Secrets, shared: &Shared) {
    for line in BufReader::new(events).lines() {
        let Ok(line) = line else { break };
        match serde_json::from_str(&line) {
            Ok(Event::Progress { message }) => shared.set(Status::Progress(message)),
            Ok(Event::Ready { address }) => {
                // A server that came back at its address still knows the session.
                let known = matches!(&*lock(&shared.status),
                    Status::Ready { address: old, .. } if *old == address);
                if !known {
                    shared.sign_in(address, secrets);
                }
            }
            Ok(Event::Failed { reason }) => shared.set(Status::Failed(reason)),
            Err(_) => {}
        }
    }
    if !matches!(&*lock(&shared.status), Status::Failed(_)) {
        shared.set(Status::Failed(
            "The process that runs the server has ended".to_owned(),
        ));
    }
}
