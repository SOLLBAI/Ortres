//! The server this app starts for itself: the packaged ortresd.
//!
//! A second process, the keeper ([`keep`]), starts and stops the server. It ends it when its
//! stdin closes, which the system does for an app that crashed, so no server stays behind without
//! an owner. Secrets only travel on that pipe and the servers' own.

mod child;
mod exposure;
mod home;
mod keeper;
mod log;
mod protocol;
mod sign_in;
mod tailscale;

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

pub use exposure::{
    DEFAULT_SERVE_PORT, Exposure, MODE_PREFERENCE, SERVE_PORT_PREFERENCE, SERVE_PREFERENCE,
};
pub use home::{Home, HomeError};
pub use keeper::keep;
pub use tailscale::magic_dns_name;

use crate::app::quiet;
use protocol::{Event, Secrets, Start};

/// The argument that makes the program a keeper.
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

/// `codesign` refuses data files in `Contents/MacOS`, so a Mac app has its parts in
/// `Contents/Resources`.
fn parts_folder(program: &Path, is_mac: bool) -> Option<PathBuf> {
    let folder = program.parent()?;
    match folder.parent() {
        Some(contents) if is_mac && folder.ends_with("Contents/MacOS") => {
            Some(contents.join("Resources"))
        }
        _ => Some(folder.to_owned()),
    }
}

/// The programs of one version, as `scripts/lib/native-package.ts` lays them out. The keeper is
/// the app's own program.
#[derive(Clone, Debug)]
pub struct Programs(PathBuf);

impl Programs {
    /// `None` for a program without a server beside it, such as a development build.
    pub fn beside(program: &Path) -> Option<Self> {
        let programs = Self(parts_folder(program, cfg!(target_os = "macos"))?);
        programs.ortresd().is_file().then_some(programs)
    }

    pub(crate) fn ortresd(&self) -> PathBuf {
        executable(&self.0.join("ortresd"), "ortresd")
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
    /// The program that keeps the server: it runs [`keep`] for [`KEEP_ARGUMENT`].
    pub keeper: PathBuf,
    pub programs: Programs,
    pub home: Home,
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
    changed: Box<dyn Fn() + Send + Sync>,
    /// Why the keeper left the asked exposure, until somebody takes it.
    fell_back: Mutex<Option<String>>,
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
}

impl LocalServer {
    /// `changed` runs on another thread whenever [`Self::status`] has a new answer.
    /// With a `fallback`, a server that does not start with `exposure` gets that one instead, and
    /// [`Self::take_fallback`] says why.
    pub fn start(
        plan: &Plan,
        exposure: Exposure,
        fallback: Option<Exposure>,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let mut keeper = quiet(&plan.keeper)
            .arg(KEEP_ARGUMENT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let secrets = Secrets::new()?;
        let (owner, events) = (keeper.stdin.take(), keeper.stdout.take());
        // From here on dropping it ends the keeper.
        let mut server = Self {
            keeper,
            owner,
            secrets: secrets.clone(),
            shared: Arc::new(Shared {
                status: Mutex::new(Status::Starting),
                changed: Box::new(changed),
                fell_back: Mutex::new(None),
            }),
            renewed: None,
        };
        let (Some(owner), Some(events)) = (&mut server.owner, events) else {
            return Err(std::io::Error::other("the keeper has no pipes"));
        };
        let start = Start {
            folder: plan.programs.0.clone(),
            home: plan.home.folder().to_owned(),
            secrets: secrets.clone(),
            exposure,
            fallback,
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

    pub fn take_fallback(&self) -> Option<String> {
        lock(&self.shared.fell_back).take()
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
            Ok(Event::FellBack { reason }) => {
                *lock(&shared.fell_back) = Some(reason);
                (shared.changed)();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mac_app_keeps_its_parts_in_resources() {
        let program = Path::new("/Apps/Ortres Native.app/Contents/MacOS/ortres-app");
        assert_eq!(
            parts_folder(program, true),
            Some(PathBuf::from("/Apps/Ortres Native.app/Contents/Resources"))
        );
        // No other system lays a package out like that.
        assert_eq!(
            parts_folder(program, false),
            Some(PathBuf::from("/Apps/Ortres Native.app/Contents/MacOS"))
        );
    }

    #[test]
    fn every_other_program_has_its_parts_beside_itself() {
        for folder in ["/build/release", "/build/MacOS", "/Contents/Helpers"] {
            let program = Path::new(folder).join("ortres-app");
            assert_eq!(parts_folder(&program, true), Some(PathBuf::from(folder)));
        }
    }
}
