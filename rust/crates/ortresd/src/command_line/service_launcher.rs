//! `__service-launcher` and `__service-preflight`, which the service manager and an install run by
//! the names that apps/server/src/serviceLauncher.ts gave them. The launcher keeps the server of
//! one home running. It starts the version that is selected, and tries a selected update first
//! ([`trial`]), which `t3 update` or the server itself asks for. `service install` changes the version
//! while this is stopped.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ortres_shared::host_process;
use ortres_store::database_maintenance::reclaim_files;
use tokio::process::{Child, Command};

use super::home::version;
use super::spec::{AUTO_BOOTSTRAP, NO_BROWSER_NAME};
use crate::cloud::boot_service::boot_service_unit_path::boot_service_unit_path;
use crate::cloud::node_self_update::runner;
use crate::cloud::pinned_runtime::pinned_runtime_paths;
use crate::cloud::service_preflight::run_service_preflight;
use crate::cloud::service_protocol::{
    SERVICE_LAUNCHER_CONTEXT_ENV, SERVICE_RESTART_PENDING_FILE, SERVICE_STOP_MARKER_FILE,
    SERVICE_UNIT_ENV, ServiceUpdateRecord, compare_exact_service_versions,
    is_exact_service_version, service_state_has_pending_update,
};
use crate::cloud::user_manager_oom::RESTORE_OOMD_WATCH_SCRIPT;
use crate::provider::antigravity_installation::free_space::read_disk;
use crate::server_ownership::is_server_ownership_held;
use crate::service_launcher::launcher::LauncherSelectionOptions;
use crate::service_launcher::restore_marker_path::{
    SqliteLock, read_service_state, runtime_exists, service_launcher_lock_path, service_state_path,
    service_task_name, serving_lock_path, try_acquire_sqlite_lock,
};
use crate::service_launcher::service_log_path::{BackupSpaceProbe, read_service_environment};
use crate::service_launcher::trial::{self, Event, Outcome};
use crate::service_launcher::{
    DISK_SPACE_RETRY_MS, LOCK_ATTEMPTS, LOCK_RETRY_MS, MIN_SERVICE_START_FREE_BYTES,
    STATE_DIR_OWNED_EXIT_CODE, STATE_DIR_OWNER_POLL_MS, ServiceUnit, register_service_task,
    run_schtasks,
};
use crate::shutdown::{self, StopRequests};
use crate::without_node;
use crate::without_node::options::SUPERVISED;

pub const LAUNCHER: &str = "__service-launcher";
pub const PREFLIGHT: &str = "__service-preflight";

/// As systemd's `RestartSec` for the launcher of Node, and longer for a server that keeps failing.
const FIRST_RESTART: Duration = Duration::from_secs(5);
const LAST_RESTART: Duration = Duration::from_secs(60);
/// For the server to end its agents. systemd and launchd wait 90 s.
const STOP_GRACE: Duration = Duration::from_secs(20);
const LOG_CHECK: Duration = Duration::from_secs(10 * 60);
const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;
const RELOAD_LIMIT: Duration = Duration::from_secs(30);

/// The exit code of the command that `args` name, if it is one of these.
pub fn run_internal(args: &[String]) -> Option<i32> {
    let (name, args) = args.split_first()?;
    match name.as_str() {
        LAUNCHER => Some(launch(args)),
        PREFLIGHT => Some(preflight(args)),
        _ => None,
    }
}

/// Pairs of an option of `names` and its value, in the order of `names`.
fn values<const N: usize>(args: &[String], names: [&str; N]) -> Option<[Option<String>; N]> {
    let mut found = [const { None }; N];
    for pair in args.chunks(2) {
        let [name, value] = pair else {
            return None;
        };
        let index = names.iter().position(|known| known == name)?;
        found[index] = Some(value.clone());
    }
    Some(found)
}

fn preflight(args: &[String]) -> i32 {
    let given = values(args, ["--database-path", "--launcher-protocol"]);
    let Some([Some(database), Some(protocol)]) = given else {
        eprintln!("{PREFLIGHT} needs --database-path and --launcher-protocol.");
        return 1;
    };
    let Ok(protocol) = protocol.parse() else {
        eprintln!("--launcher-protocol has to be a number.");
        return 1;
    };
    let result = run_service_preflight(&database, protocol, &version());
    match serde_json::to_string(&result) {
        Ok(result) => {
            println!("{result}");
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

/// Task Scheduler can neither set variables nor redirect output, so a task passes these.
#[derive(Default)]
struct Given {
    base_dir: Option<String>,
    log_file: Option<String>,
    unit: Option<String>,
}

fn launch(args: &[String]) -> i32 {
    let names = ["--base-dir", "--log-file", "--service-unit"];
    let given = values(args, names).map(|[base_dir, log_file, unit]| Given {
        base_dir,
        log_file,
        unit,
    });
    let result = match given {
        Some(given) => crate::runtime()
            .map_err(|error| error.to_string())
            .and_then(|runtime| {
                shutdown::run_to_end(runtime, keep_running(given), shutdown::RUNTIME_GRACE)
            }),
        None => Err("These are not options of the Ortres service launcher.".to_owned()),
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("[service-launcher] {error}");
            1
        }
    }
}

/// Where the launcher and its server write, if not to what the service manager gave them.
struct Log(Option<File>);

impl Log {
    fn open(path: Option<&str>) -> Result<Self, String> {
        let Some(path) = path else {
            return Ok(Self(None));
        };
        let mut options = OpenOptions::new();
        options.append(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options
            .open(path)
            .map_err(|error| format!("Could not open {path}: {error}"))?;
        Ok(Self(Some(file)))
    }

    /// A full disk must not stop the launcher.
    fn line(&self, text: &str) {
        let line = format!("[service-launcher] {text}\n");
        let _ = match &self.0 {
            Some(file) => (&mut &*file).write_all(line.as_bytes()),
            None => std::io::stderr().write_all(line.as_bytes()),
        };
    }

    fn stdio(&self) -> Result<Stdio, String> {
        match &self.0 {
            Some(file) => file
                .try_clone()
                .map(Stdio::from)
                .map_err(|error| error.to_string()),
            None => Ok(Stdio::inherit()),
        }
    }
}

/// `boundServiceLog`: the service manager holds the log open for appending, so it is copied and
/// emptied in place.
fn bound_log(path: &Path) {
    if std::fs::metadata(path).is_ok_and(|log| log.len() > MAX_LOG_BYTES) {
        let mut archive = path.as_os_str().to_owned();
        archive.push(".1");
        let _ = std::fs::copy(path, PathBuf::from(archive));
        if let Ok(log) = OpenOptions::new().write(true).open(path) {
            let _ = log.set_len(0);
        }
    }
}

async fn keep_log_short(path: Option<String>) {
    let Some(path) = path.map(PathBuf::from) else {
        return std::future::pending().await;
    };
    loop {
        let log = path.clone();
        let _ = tokio::task::spawn_blocking(move || bound_log(&log)).await;
        tokio::time::sleep(LOG_CHECK).await;
    }
}

/// Those of `t3 serve`, and that this launcher starts the server again.
fn server_arguments() -> [String; 4] {
    [
        without_node::ARGUMENT.to_owned(),
        format!("--{AUTO_BOOTSTRAP}=false"),
        format!("--{NO_BROWSER_NAME}=true"),
        format!("--{SUPERVISED}=true"),
    ]
}

async fn reload_with(program: &str, args: &[&str]) {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let error = match tokio::time::timeout(RELOAD_LIMIT, command.status()).await {
        Ok(Ok(status)) if status.success() => return,
        Ok(Ok(status)) => status.to_string(),
        Ok(Err(error)) => error.to_string(),
        Err(_) => "it took too long".to_owned(),
    };
    eprintln!("[service-launcher] {program} did not work: {error}");
}

async fn reload_units() {
    match host_process::platform() {
        "win32" => {
            let variable = |name| std::env::var(name).unwrap_or_default();
            let task = service_task_name(&variable("USERDOMAIN"), &variable("USERNAME"));
            let Some(unit) = unit_path().await else {
                return;
            };
            let schtasks = |args: Vec<String>| async move { run_schtasks(&args).await };
            if let Err(error) = register_service_task(&unit, &task, schtasks).await {
                eprintln!("[service-launcher] Could not register {task}: {error}");
            }
        }
        "linux" => {
            reload_with("systemctl", &["--user", "daemon-reload"]).await;
            // A reload drops what `service protect` set for the user manager.
            reload_with("/bin/sh", &["-c", RESTORE_OOMD_WATCH_SCRIPT]).await;
        }
        _ => {}
    }
}

/// With the variables of the service manager, not with those of `service.env`.
async fn unit_path() -> Option<String> {
    let home = host_process::home_directory();
    let environment = host_process::environment();
    boot_service_unit_path(host_process::platform(), &home, &environment, &runner()).await
}

/// `serviceUnitFromEnvironment`. `name` is what the manager said that it started.
async fn service_unit(name: Option<&str>) -> Option<ServiceUnit> {
    let name = name.map(str::trim).filter(|name| !name.is_empty())?;
    let path = unit_path().await?;
    let is_it = Path::new(&path)
        .file_name()
        .is_some_and(|file| file == name);
    is_it.then(|| ServiceUnit {
        path,
        reload: Arc::new(|| Box::pin(reload_units())),
    })
}

struct Launcher {
    base_dir: String,
    environment: Vec<(String, String)>,
    unit: Option<String>,
    log: Log,
    stop: StopRequests,
    /// Also when that came while a server was ending, so that no other one starts.
    is_asked: bool,
}

enum Next {
    /// Of this version.
    Server(String, Box<Child>),
    Asked,
    Owned,
}

enum Ended {
    Asked,
    /// With what the server ended with.
    Alone(Option<i32>),
}

async fn keep_running(given: Given) -> Result<(), String> {
    let stop = StopRequests::new().map_err(|error| error.to_string())?;
    let mut inherited: Vec<(String, String)> = host_process::environment()
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
        .collect();
    let mut set = |name: &str, value: String| {
        inherited.retain(|(key, _)| !key.eq_ignore_ascii_case(name));
        inherited.push((name.to_owned(), value));
    };
    let base_dir = given
        .base_dir
        .or_else(|| std::env::var("ORTRES_HOME").ok())
        .filter(|base_dir| !base_dir.trim().is_empty())
        .ok_or("ORTRES_HOME is required by the Ortres service launcher.")?;
    set("ORTRES_HOME", base_dir.clone());
    if let Some(unit) = given.unit {
        set(SERVICE_UNIT_ENV, unit);
    }
    let mut environment = read_service_environment(&base_dir, &inherited).await?;
    let is_set = |name: &str| environment.iter().any(|(key, _)| key == name);
    // Of a service from before that setting. `service install` writes it for a new one.
    if !is_set("ORTRES_LAN") && !is_set("ORTRES_HOST") {
        environment.push(("ORTRES_LAN".to_owned(), "true".to_owned()));
    }
    let log = Log::open(given.log_file.as_deref())?;
    let unit = inherited
        .into_iter()
        .find(|(name, _)| name == SERVICE_UNIT_ENV);
    let launcher = Launcher {
        environment,
        unit: unit.map(|(_, unit)| unit),
        log,
        stop,
        is_asked: false,
        base_dir,
    };
    tokio::select! {
        ended = launcher.run() => ended,
        () = keep_log_short(given.log_file) => Ok(()),
    }
}

impl Launcher {
    /// `false` when it was asked to stop meanwhile.
    async fn wait(&mut self, time: Duration) -> bool {
        if !self.is_asked {
            tokio::select! {
                () = tokio::time::sleep(time) => {}
                () = self.stop.next() => self.is_asked = true,
            }
        }
        !self.is_asked
    }

    fn runtime_file(&self, name: &str) -> PathBuf {
        Path::new(&self.base_dir).join("runtime").join(name)
    }

    async fn run(mut self) -> Result<(), String> {
        let _only_one = if cfg!(windows) {
            let lock = self.own_launcher_lock().await?;
            if lock.is_none() {
                return Ok(());
            }
            lock
        } else {
            None
        };
        let _ = std::fs::remove_file(self.runtime_file(SERVICE_STOP_MARKER_FILE));
        self.finish_update().await?;
        let mut delay = FIRST_RESTART;
        loop {
            if !self.wait_for_disk_space().await {
                return Ok(());
            }
            let (version, mut child) = match self.next_server().await? {
                Next::Server(version, child) => (version, *child),
                Next::Asked => return Ok(()),
                Next::Owned => {
                    if !self.wait_for_home().await {
                        return Ok(());
                    }
                    continue;
                }
            };
            let started = Instant::now();
            let pid = child.id().unwrap_or_default();
            self.log.line(&format!("Started t3@{version} (pid {pid})."));
            // Tells an SSH launch that this home has a server.
            let serving = try_acquire_sqlite_lock(&serving_lock_path(&self.base_dir), 250);
            let ended = tokio::select! {
                status = child.wait() => {
                    let status = status.map_err(|error| error.to_string())?;
                    Ended::Alone(status.code())
                }
                () = self.stop.next() => Ended::Asked,
            };
            match ended {
                Ended::Asked => {
                    self.stop_for_good(child).await;
                    return Ok(());
                }
                Ended::Alone(Some(STATE_DIR_OWNED_EXIT_CODE)) => {
                    drop(serving);
                    if !self.wait_for_home().await {
                        return Ok(());
                    }
                    delay = FIRST_RESTART;
                }
                Ended::Alone(_) if self.is_update_selected() => {
                    drop(serving);
                    self.log.line("The server ended for an update.");
                    delay = FIRST_RESTART;
                }
                Ended::Alone(Some(0)) if self.is_repair_asked() => {
                    drop(serving);
                    self.log
                        .line("The server ended to reclaim database space. It starts again.");
                    delay = FIRST_RESTART;
                }
                Ended::Alone(code) => {
                    drop(serving);
                    if started.elapsed() > LAST_RESTART {
                        delay = FIRST_RESTART;
                    }
                    let code = code.map_or_else(|| "a signal".to_owned(), |code| code.to_string());
                    self.log.line(&format!(
                        "The server ended unexpectedly ({code}). It starts again in {} s.",
                        delay.as_secs()
                    ));
                    if !self.wait(delay).await {
                        return Ok(());
                    }
                    delay = (delay * 2).min(LAST_RESTART);
                }
            }
        }
    }

    /// A server that was asked to update selects the update and ends.
    fn is_update_selected(&self) -> bool {
        let state = std::fs::read_to_string(service_state_path(&self.base_dir));
        state.is_ok_and(|state| service_state_has_pending_update(&state))
    }

    /// Settings asked for it, and the next server does it before it opens the database.
    fn is_repair_asked(&self) -> bool {
        let state_dir = Path::new(&self.base_dir).join("userdata");
        let (request, _) = reclaim_files(&state_dir.join("statev2.sqlite").to_string_lossy());
        Path::new(&request).exists()
    }

    /// A launcher that is stopping still has it. `None` when this one was asked to stop too.
    async fn own_launcher_lock(&mut self) -> Result<Option<SqliteLock>, String> {
        let path = service_launcher_lock_path(&self.base_dir);
        for _ in 0..LOCK_ATTEMPTS {
            if let Some(lock) = try_acquire_sqlite_lock(&path, 0)? {
                return Ok(Some(lock));
            }
            if !self.wait(Duration::from_millis(LOCK_RETRY_MS)).await {
                return Ok(None);
            }
        }
        Err("Another Ortres service launcher still runs for this T3 home.".to_owned())
    }

    async fn wait_for_disk_space(&mut self) -> bool {
        let mut is_told = false;
        loop {
            let folder = Path::new(&self.base_dir);
            let free = [folder.to_owned(), folder.join("userdata")];
            let free = free.iter().filter_map(|folder| Some(read_disk(folder)?.1));
            let Some(free) = free
                .min()
                .filter(|free| *free < MIN_SERVICE_START_FREE_BYTES)
            else {
                return true;
            };
            if !is_told {
                self.log.line(&format!(
                    "Ortres needs at least {MIN_SERVICE_START_FREE_BYTES} bytes free before starting the server; {free} bytes available. Waiting for free space before retrying."
                ));
                is_told = true;
            }
            if !self.wait(Duration::from_millis(DISK_SPACE_RETRY_MS)).await {
                return false;
            }
        }
    }

    async fn selection_options(&self) -> LauncherSelectionOptions {
        LauncherSelectionOptions {
            backup_space_probe: BackupSpaceProbe::of_host(),
            service_unit: service_unit(self.unit.as_deref()).await,
        }
    }

    async fn finish_update(&self) -> Result<(), String> {
        let state = read_service_state(&service_state_path(&self.base_dir)).await?;
        if !matches!(state.update, Some(ServiceUpdateRecord::Pending(_)) | None) {
            trial::finish(&self.base_dir, &state, self.selection_options().await).await;
        }
        Ok(())
    }

    /// Starts what is selected. A selected update is tried first.
    async fn next_server(&mut self) -> Result<Next, String> {
        while !self.is_asked {
            let state = read_service_state(&service_state_path(&self.base_dir)).await?;
            let Some(ServiceUpdateRecord::Pending(update)) = &state.update else {
                let version = state.active_version;
                if !runtime_exists(&self.base_dir, &version).await {
                    return Err(format!(
                        "Selected t3@{version} runtime is missing or incomplete."
                    ));
                }
                self.forget_awaited_restart(&version);
                let child = self.spawn(&version, None)?;
                return Ok(Next::Server(version, Box::new(child)));
            };
            self.forget_awaited_restart(&update.target_version);
            let base_dir = self.base_dir.clone();
            let options = self.selection_options().await;
            match trial::go_on(self, &base_dir, &state, update, options).await? {
                Outcome::Committed(child) => {
                    return Ok(Next::Server(update.target_version.clone(), Box::new(child)));
                }
                Outcome::Returned => {}
                Outcome::Owned => return Ok(Next::Owned),
                Outcome::Asked(child) => {
                    if let Some(child) = child {
                        self.stop_for_good(child).await;
                    }
                    return Ok(Next::Asked);
                }
            }
        }
        Ok(Next::Asked)
    }

    /// A server that finds the file ends at once, as it is not the version that was waited for.
    fn forget_awaited_restart(&self, version: &str) {
        let pending = self.runtime_file(SERVICE_RESTART_PENDING_FILE);
        let awaited = std::fs::read_to_string(&pending).unwrap_or_default();
        let awaited = awaited.trim();
        if is_exact_service_version(awaited)
            && compare_exact_service_versions(awaited, version) <= 0
        {
            let _ = std::fs::remove_file(pending);
        }
    }

    /// `context` is for a server on trial.
    fn spawn(&self, version: &str, context: Option<&str>) -> Result<Child, String> {
        let program = pinned_runtime_paths(&self.base_dir, version, host_process::platform());
        let environment = self.environment.iter();
        let environment = environment
            .filter(|(name, _)| name != SERVICE_LAUNCHER_CONTEXT_ENV)
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .chain(context.map(|context| (SERVICE_LAUNCHER_CONTEXT_ENV, context)));
        Command::new(&program.entry_path)
            .args(server_arguments())
            .env_clear()
            .envs(environment)
            .stdin(Stdio::null())
            .stdout(self.log.stdio()?)
            .stderr(self.log.stdio()?)
            .spawn()
            .map_err(|error| format!("Could not start {}: {error}", program.entry_path))
    }

    async fn stop_for_good(&mut self, child: Child) {
        // The server reads it while it ends.
        let _ = std::fs::write(self.runtime_file(SERVICE_STOP_MARKER_FILE), "");
        self.stop_server(child).await;
    }

    async fn stop_server(&mut self, mut child: Child) {
        // Windows told it too, as it has the same console, and there is no other way to ask.
        if cfg!(windows) {
            let grace = shutdown::within(STOP_GRACE, Duration::from_millis(500));
            if tokio::time::timeout(grace, child.wait()).await.is_ok() {
                return;
            }
        }
        let asked = async {
            self.stop.next().await;
            self.is_asked = true;
        };
        shutdown::stop_child(&mut child, STOP_GRACE, asked).await;
    }

    /// Asks twice, as a desktop app that restarts frees the home for a moment.
    async fn wait_for_home(&mut self) -> bool {
        self.log.line(
            "Another Ortres server owns this T3 home. This service starts again once it stops.",
        );
        let state = Path::new(&self.base_dir)
            .join("userdata")
            .join("server-runtime.json");
        let mut free = 0;
        while free < 2 {
            if !self
                .wait(Duration::from_millis(STATE_DIR_OWNER_POLL_MS))
                .await
            {
                return false;
            }
            free = if is_server_ownership_held(&state) {
                0
            } else {
                free + 1
            };
        }
        self.log
            .line("The T3 home is free again. Starting the server.");
        true
    }
}

impl trial::Machine for Launcher {
    type Server = Child;

    fn start(&mut self, version: &str, context: &str) -> Result<Child, String> {
        self.spawn(version, Some(context))
    }

    async fn watch(&mut self, server: &mut Child, time: Duration) -> Event {
        tokio::select! {
            biased;
            ended = server.wait() => Event::Ended(ended.ok().and_then(|status| status.code())),
            () = self.stop.next() => {
                self.is_asked = true;
                Event::Asked
            }
            () = tokio::time::sleep(time) => Event::Elapsed,
        }
    }

    async fn stop(&mut self, server: Child) {
        self.stop_server(server).await;
    }

    async fn wait(&mut self, time: Duration) -> bool {
        Self::wait(self, time).await
    }

    async fn wait_for_space(&mut self) -> bool {
        !self.is_asked && self.wait_for_disk_space().await
    }

    fn log(&self, text: &str) {
        self.log.line(text);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::without_node::options::Given;

    fn line(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn reads_options_only_in_pairs() {
        let names = ["--one", "--two"];
        assert_eq!(values(&[], names), Some([None, None]));
        assert_eq!(
            values(&line(&["--two", "2"]), names),
            Some([None, Some("2".to_owned())])
        );
        for args in [&["--one"][..], &["--three", "3"], &["--one", "1", "--two"]] {
            assert_eq!(values(&line(args), names), None);
        }
    }

    #[test]
    fn leaves_other_words_alone() {
        for args in [&[][..], &["serve"], &["--attach"], &["--without-node"]] {
            assert_eq!(run_internal(&line(args)), None);
        }
    }

    #[test]
    fn starts_a_server_that_knows_it_is_started_again() {
        let environment = vec![("ORTRES_HOME".to_owned(), Some("home".to_owned()))];
        let args = server_arguments().into_iter().skip(1);
        let given = Given::parse(args, environment).unwrap();
        let options = given.resolve(None, Path::new("/"), "/home/user").unwrap();
        assert!(options.starts_again());
        assert!(options.is_headless);
        assert!(!options.bootstraps_project && !options.opens_browser);
    }

    fn launcher(home: &Path) -> Launcher {
        Launcher {
            base_dir: home.to_string_lossy().into_owned(),
            environment: Vec::new(),
            unit: None,
            log: Log(None),
            stop: StopRequests::new().unwrap(),
            is_asked: false,
        }
    }

    #[tokio::test]
    async fn knows_a_server_that_ended_for_an_update() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("runtime")).unwrap();
        let launcher = launcher(home.path());
        assert!(!launcher.is_update_selected());
        for (status, is_selected) in [("pending", true), ("committed", false)] {
            let state = serde_json::json!({ "update": { "status": status } });
            std::fs::write(service_state_path(&launcher.base_dir), state.to_string()).unwrap();
            assert_eq!(launcher.is_update_selected(), is_selected);
        }
    }

    #[tokio::test]
    async fn knows_a_server_that_ended_for_a_repair() {
        let home = tempfile::tempdir().unwrap();
        let state_dir = home.path().join("userdata");
        std::fs::create_dir(&state_dir).unwrap();
        let launcher = launcher(home.path());
        assert!(!launcher.is_repair_asked());
        std::fs::write(state_dir.join("reclaim-requested"), "1").unwrap();
        assert!(launcher.is_repair_asked());
    }

    #[test]
    fn empties_a_long_log_in_place() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("boot-service.log");
        let log = Log::open(Some(&path.to_string_lossy())).unwrap();
        log.line("first");
        bound_log(&path);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[service-launcher] first\n"
        );
        // Windows lets a handle that only appends change no length.
        let long = OpenOptions::new().write(true).open(&path).unwrap();
        long.set_len(MAX_LOG_BYTES + 1).unwrap();
        bound_log(&path);
        log.line("second");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[service-launcher] second\n"
        );
        let archive = std::fs::metadata(folder.path().join("boot-service.log.1")).unwrap();
        assert_eq!(archive.len(), MAX_LOG_BYTES + 1);
    }
}
