use std::ffi::OsStr;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use ortres_shared::host_process;
use ortres_shared::managed_policy_file::run::{WINDOWS_POLICY_KEY, managed_policy_path};
use ortres_shared::windows_system::{windows_powershell_path, windows_system32_path};
use reqwest::Url;

use super::client::{Host, Outcome, update};
use super::{During as _, Root, UpdateError, Updates, package, signature};

// The Electron app's times.
const STARTUP_DELAY: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
const NETWORK_TIMEOUT: Duration = Duration::from_secs(60);

/// Looks for updates in the background while the app runs, and installs the one the user asks for.
/// `None` in a build that is not installed or has no feed.
pub fn start() -> Option<Arc<Updates>> {
    let program = std::env::current_exe().ok()?;
    let (root, version) = Root::of_program(&program)?;
    let running = match package::read(&root.version_folder(&version)) {
        Ok(running) if running.updates.is_some() => running,
        Ok(_) => return None,
        Err(error) => {
            eprintln!("Updates are off: {error}");
            return None;
        }
    };
    let (sender, clicks) = channel();
    let updates = Arc::new(Updates::new(root.clone(), sender));
    let offer = Arc::clone(&updates);
    let checks = move || {
        let mut wait = STARTUP_DELAY;
        loop {
            let agreed = match clicks.recv_timeout(wait) {
                Ok(version) => Some(version),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            wait = CHECK_INTERVAL;
            let result = if is_turned_off() {
                Ok(Outcome::Off)
            } else {
                System::new(&running)
                    .and_then(|mut system| update(&root, &running, &mut system, agreed.as_deref()))
            };
            if let Err(error) = &result {
                eprintln!("Could not update: {error}");
            }
            offer.settle(agreed, result);
        }
    };
    match std::thread::Builder::new()
        .name("updates".to_owned())
        .spawn(checks)
    {
        Ok(_) => Some(updates),
        Err(error) => {
            eprintln!("Could not look for updates: {error}");
            None
        }
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// This app does not read an administrator's policy yet, so it takes any policy as a refusal.
fn is_turned_off() -> bool {
    let by_user = env("ORTRES_DISABLE_AUTO_UPDATE")
        .is_some_and(|value| matches!(value.trim(), "1" | "true" | "yes" | "on"));
    by_user
        || Path::new(&managed_policy_path(host_process::platform())).exists()
        || (cfg!(windows) && has_registry_policy())
}

fn has_registry_policy() -> bool {
    // It answers 1 for a key that does not exist.
    quiet(windows_system32_path(&env, "reg.exe"))
        .args(["query", WINDOWS_POLICY_KEY])
        .stdout(Stdio::null())
        .status()
        .map_or(true, |status| status.code() != Some(1))
}

/// A console program without its window.
pub fn quiet(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Opens a text for a user who has just clicked the app's shortcut and would see nothing.
pub fn show_text(file: &Path) {
    if !cfg!(windows) {
        return;
    }
    let env = |name: &str| std::env::var(name).ok();
    let opened = quiet(windows_system32_path(&env, "notepad.exe"))
        .arg(file)
        // It may stay open, and Windows removes no folder that a program works in.
        .current_dir(std::env::temp_dir())
        .stdout(Stdio::null())
        .spawn();
    if let Err(error) = opened {
        eprintln!("Could not show {}: {error}", file.display());
    }
}

pub struct System {
    client: reqwest::Client,
    runtime: tokio::runtime::Runtime,
}

impl System {
    fn new(running: &package::Package) -> Result<Self, UpdateError> {
        let feed = running
            .updates
            .as_ref()
            .and_then(|source| Url::parse(&source.feed).ok())
            .ok_or(UpdateError::Feed("its address is not valid"))?;
        Self::for_feed(&feed)
    }

    /// Plain HTTP only works for a feed on this machine, as `scripts/mock-update-server.ts` is.
    pub fn for_feed(feed: &Url) -> Result<Self, UpdateError> {
        let local = matches!(feed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        let client = reqwest::Client::builder()
            .https_only(!local)
            .connect_timeout(NETWORK_TIMEOUT)
            .read_timeout(NETWORK_TIMEOUT)
            .build()
            .map_err(download_error)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .during("start the updater")?;
        Ok(Self { client, runtime })
    }

    /// Hands every piece of the answer to `take`, up to `limit` bytes.
    fn get(
        &self,
        url: &str,
        limit: u64,
        mut take: impl FnMut(&[u8]) -> Result<(), UpdateError>,
    ) -> Result<(), UpdateError> {
        self.runtime.block_on(async {
            let answer = self.client.get(url).send().await;
            let mut answer = answer
                .and_then(reqwest::Response::error_for_status)
                .map_err(download_error)?;
            let mut size = 0;
            while let Some(piece) = answer.chunk().await.map_err(download_error)? {
                size += piece.len() as u64;
                if size > limit {
                    return Err(UpdateError::Download(format!(
                        "there are more than {limit} bytes"
                    )));
                }
                take(&piece)?;
            }
            Ok(())
        })
    }
}

fn download_error(error: reqwest::Error) -> UpdateError {
    UpdateError::Download(error.without_url().to_string())
}

impl Host for System {
    fn read_feed(&mut self, url: &str) -> Result<String, UpdateError> {
        let mut feed = Vec::new();
        self.get(url, 64 * 1024, |piece| {
            feed.extend_from_slice(piece);
            Ok(())
        })?;
        String::from_utf8(feed).map_err(|_| UpdateError::Feed("it is not text"))
    }

    fn download(&mut self, url: &str, to: &Path, limit: u64) -> Result<(), UpdateError> {
        let mut file = std::fs::File::create(to).during("save the download")?;
        self.get(url, limit, |piece| {
            file.write_all(piece).during("save the download")
        })?;
        file.sync_all().during("save the download")
    }

    fn publisher(&mut self, file: &Path) -> Result<String, UpdateError> {
        let answer = quiet(windows_powershell_path(&env))
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                signature::SCRIPT,
            ])
            .env(signature::FILE_ENV, file)
            // PowerShell 7 leaves its own modules here, and Windows PowerShell cannot load them.
            .env_remove("PSModulePath")
            .output()
            .during("check the signature")?;
        signature::publisher(&String::from_utf8_lossy(&answer.stdout))
    }

    fn unpack(&mut self, installer: &Path, root: &Path) -> Result<(), UpdateError> {
        let mut command = Command::new(installer);
        command.args(["/S", "/UNPACK"]);
        // NSIS takes the rest of the line as the folder, and quotes as part of it.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command.raw_arg(format!("/D={}", root.display()));
        }
        #[cfg(not(windows))]
        command.arg(format!("/D={}", root.display()));
        if command.status().during("run the installer")?.success() {
            Ok(())
        } else {
            Err(UpdateError::Installer)
        }
    }
}
