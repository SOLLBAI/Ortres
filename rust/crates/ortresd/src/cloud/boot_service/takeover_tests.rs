//! The service manager is the made-up machine of `plan_for_unit::harness`; nothing here starts a
//! process or asks this system for a service.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::json;

use super::super::default_systemd_unit_dir::join_path;
use super::super::plan_for_unit::harness::*;
use super::*;

const NEW: &str = "1.2.4";
const PLATFORMS: [&str; 3] = ["linux", "darwin", "win32"];

/// Answers for the new server once the service manager was told to start it.
struct MadeUp {
    harness: Arc<Harness>,
    state_dir: PathBuf,
    starts: AtomicBool,
    blocked: AtomicBool,
    slept: AtomicUsize,
    progress_sleeps: AtomicUsize,
    progress_removed_at: AtomicUsize,
    answer_after: AtomicUsize,
}

fn is_start(command: &str) -> bool {
    command == "systemctl --user restart ortres.service"
        || command.starts_with("launchctl bootstrap ")
        || command.contains("schtasks.exe /Run ")
}

impl System for MadeUp {
    fn run(
        &self,
        input: ProcessRunInput,
    ) -> BoxFuture<'static, Result<ProcessRunOutput, ProcessRunError>> {
        assert_eq!(input.args[0], "__service-preflight");
        let answer = if self.blocked.load(Ordering::SeqCst) {
            json!({ "status": "blocked", "version": NEW, "reason": "A newer build wrote it." })
        } else {
            let launcher_protocol = SERVICE_LAUNCHER_PROTOCOL;
            json!({ "status": "ready", "version": NEW, "launcherProtocol": launcher_protocol })
        };
        Box::pin(std::future::ready(Ok(ProcessRunOutput {
            stdout: answer.to_string(),
            stderr: String::new(),
            code: Some(0),
            timed_out: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: false,
            stderr_invalid_utf8: false,
        })))
    }

    fn sleep(&self, _: Duration) -> BoxFuture<'static, ()> {
        let slept = self.slept.fetch_add(1, Ordering::SeqCst) + 1;
        let is_started = self.harness.commands().iter().any(|line| is_start(line));
        if is_started && database_text(&self.state_dir) != "new" {
            // As the new server upgrades it, also when it fails later.
            write_database(&self.state_dir, "new");
        }
        if is_started && self.starts.load(Ordering::SeqCst) {
            record_server(&self.state_dir, "2026-02-02T00:00:00.000Z");
        }
        let progress_path = self.state_dir.join(STARTUP_PROGRESS_FILE);
        if slept <= self.progress_sleeps.load(Ordering::SeqCst) {
            std::fs::write(&progress_path, format!("{{\"sequence\":{slept}}}")).unwrap();
        }
        if self.progress_removed_at.load(Ordering::SeqCst) == slept {
            let _ = std::fs::remove_file(&progress_path);
        }
        let answer_after = self.answer_after.load(Ordering::SeqCst);
        if answer_after > 0 && slept >= answer_after {
            record_server(&self.state_dir, "2026-02-02T00:00:00.000Z");
        }
        Box::pin(std::future::ready(()))
    }

    fn answers(&self, origin: &str) -> BoxFuture<'static, bool> {
        assert_eq!(origin, "http://127.0.0.1:3773");
        Box::pin(std::future::ready(true))
    }

    fn remove_later(&self, _: &Path) -> Result<(), String> {
        panic!("a takeover removes no running program")
    }
}

fn write_database(state_dir: &Path, text: &str) {
    let database = Connection::open(state_dir.join("statev2.sqlite")).unwrap();
    let make = "CREATE TABLE IF NOT EXISTS made (by TEXT); DELETE FROM made;";
    database.execute_batch(make).unwrap();
    database
        .execute("INSERT INTO made VALUES (?1)", [text])
        .unwrap();
}

fn database_text(state_dir: &Path) -> String {
    let database = Connection::open(state_dir.join("statev2.sqlite")).unwrap();
    database
        .query_row("SELECT by FROM made", [], |row| row.get(0))
        .unwrap()
}

fn record_server(state_dir: &Path, started_at: &str) {
    let state = json!({
        "version": 1,
        "pid": std::process::id(),
        "port": 3773,
        "origin": "http://127.0.0.1:3773",
        "startedAt": started_at,
    });
    std::fs::write(runtime_state(state_dir), state.to_string()).unwrap();
}

struct Machine {
    harness: Arc<Harness>,
    made_up: Arc<MadeUp>,
    system: Arc<dyn System>,
    service: BootService,
    program: PathBuf,
    state_dir: PathBuf,
}

impl Machine {
    /// With the program in a folder as it is unpacked, and a database that Node wrote.
    async fn new(platform: &str) -> Self {
        let harness = Arc::new(Harness::on(platform));
        let state_dir = Path::new(&harness.base_dir).join("userdata");
        std::fs::create_dir_all(&state_dir).unwrap();
        write_database(&state_dir, "old");
        let folder = Path::new(&harness.home).join("unpacked");
        std::fs::create_dir_all(folder.join("client")).unwrap();
        std::fs::write(folder.join("client").join("index.html"), "app").unwrap();
        let monitor = folder.join("resource-monitor");
        std::fs::create_dir_all(&monitor).unwrap();
        let name = binary_name(host_process::platform());
        std::fs::write(monitor.join(name), "monitor").unwrap();
        let program = folder.join("ortresd");
        std::fs::write(&program, "ortresd").unwrap();
        let service = harness.service_without_runtime(ServiceOptions {
            version: NEW.to_owned(),
            ..harness.options()
        });
        let made_up = Arc::new(MadeUp {
            harness: Arc::clone(&harness),
            state_dir: state_dir.clone(),
            starts: AtomicBool::new(true),
            blocked: AtomicBool::new(false),
            slept: AtomicUsize::new(0),
            progress_sleeps: AtomicUsize::new(0),
            progress_removed_at: AtomicUsize::new(0),
            answer_after: AtomicUsize::new(0),
        });
        Self {
            service: service.await,
            system: made_up.clone(),
            made_up,
            harness,
            program,
            state_dir,
        }
    }

    /// Installs the service that is there before, and forgets how.
    async fn with_node(platform: &str) -> (Self, Vec<u8>) {
        let machine = Self::new(platform).await;
        let plan = machine.harness.service().await.installed().await;
        record_server(&machine.state_dir, "2026-01-01T00:00:00.000Z");
        machine.harness.clear_commands();
        let unit = std::fs::read(&plan.unit_path).unwrap();
        (machine, unit)
    }

    fn unit_path(&self) -> String {
        self.service.0.require_manager().unwrap().unit_path
    }

    async fn take_over(&self) -> Result<TakenOver, String> {
        let newcomer = Newcomer {
            program: &self.program,
            state_dir: &self.state_dir,
            allow_downgrade: false,
        };
        let taken = self.service.take_over(&self.system, newcomer).await;
        taken.map_err(|error| error.reason)
    }

    fn is_stopped(&self) -> bool {
        let commands = self.harness.commands();
        commands.iter().any(|line| {
            line == "systemctl --user stop ortres.service"
                || line.starts_with("launchctl bootout ")
                || line.contains("schtasks.exe /End ")
        })
    }
}

#[tokio::test]
async fn takes_the_place_of_the_service_and_keeps_the_old_database() {
    for platform in PLATFORMS {
        let (machine, _) = Machine::with_node(platform).await;
        let taken = machine.take_over().await.unwrap();
        assert!(taken.was_installed, "{platform}");
        assert_eq!(machine.harness.state(), state_of(NEW));
        let unit = decode_service_unit(&std::fs::read(machine.unit_path()).unwrap());
        let paths = &machine.service.0.runtime_paths;
        assert!(unit.contains(&paths.entry_path), "{platform}: {unit}");
        assert_eq!(read(&paths.entry_path), "ortresd");
        let index = join_path(platform, &[&paths.version_dir, "client", "index.html"]);
        assert_eq!(read(&index), "app");
        let monitor = binary_name(host_process::platform());
        let monitor = join_path(
            platform,
            &[&paths.version_dir, "resource-monitor", &monitor],
        );
        assert_eq!(read(&monitor), "monitor");
        assert!(machine.service.has_program(&machine.program));

        assert_eq!(database_text(&machine.state_dir), "new");
        let backup = Path::new(&taken.backup.unwrap()).to_owned();
        let kept: Vec<_> = std::fs::read_dir(backup.parent().unwrap())
            .unwrap()
            .collect();
        assert_eq!(kept.len(), 1, "{platform}");
    }
}

#[tokio::test]
async fn puts_the_service_and_its_database_back_when_the_new_server_does_not_answer() {
    for platform in PLATFORMS {
        let (machine, unit) = Machine::with_node(platform).await;
        machine.made_up.starts.store(false, Ordering::SeqCst);
        let error = machine.take_over().await.unwrap_err();
        assert!(
            error.starts_with("The new server did not answer within two minutes."),
            "{platform}: {error}"
        );
        assert!(
            error.ends_with(" The service runs again as before."),
            "{platform}: {error}"
        );
        assert_eq!(std::fs::read(machine.unit_path()).unwrap(), unit);
        assert_eq!(machine.harness.state(), state_of("1.2.3"));
        assert_eq!(database_text(&machine.state_dir), "old", "{platform}");
        let commands = machine.harness.commands();
        assert!(is_start(commands.last().unwrap()), "{platform}");
    }
}

#[tokio::test]
async fn leaves_a_service_that_was_off_off_when_it_goes_back() {
    let (machine, unit) = Machine::with_node("linux").await;
    machine.harness.control(|manager| {
        manager.active = false;
        manager.enabled = false;
    });
    machine.made_up.starts.store(false, Ordering::SeqCst);
    let error = machine.take_over().await.unwrap_err();
    assert!(error.ends_with(" Everything is as it was before."));
    assert_eq!(std::fs::read(machine.unit_path()).unwrap(), unit);
    let commands = machine.harness.commands();
    assert_eq!(
        commands.last().unwrap(),
        "systemctl --user disable --now ortres.service"
    );
}

#[tokio::test]
async fn takes_nothing_over_without_a_backup() {
    let (machine, unit) = Machine::with_node("linux").await;
    // The copy needs a file where this makes a folder.
    let database = machine.state_dir.join("statev2.sqlite");
    std::fs::remove_file(&database).unwrap();
    std::fs::create_dir(&database).unwrap();
    let error = machine.take_over().await.unwrap_err();
    assert!(
        error.starts_with("Could not back up the database: ")
            && error.ends_with(" The service runs again as before."),
        "{error}"
    );
    assert_eq!(std::fs::read(machine.unit_path()).unwrap(), unit);
    assert_eq!(machine.harness.state(), state_of("1.2.3"));
}

#[tokio::test]
async fn starts_the_service_again_when_another_server_keeps_the_home() {
    let (machine, unit) = Machine::with_node("linux").await;
    let _held = hold_server_ownership_lock(&runtime_state(&machine.state_dir)).unwrap();
    let error = machine.take_over().await.unwrap_err();
    assert!(
        error.starts_with("The Ortres server at http://127.0.0.1:3773 (pid "),
        "{error}"
    );
    assert!(error.ends_with(" The service runs again as before."));
    assert_eq!(
        machine.made_up.slept.load(Ordering::SeqCst),
        FREE_ATTEMPTS - 1
    );
    assert_eq!(std::fs::read(machine.unit_path()).unwrap(), unit);
}

#[tokio::test]
async fn refuses_while_the_old_service_still_runs() {
    // The preflight of the new version.
    let (machine, _) = Machine::with_node("linux").await;
    machine.made_up.blocked.store(true, Ordering::SeqCst);
    let error = machine.take_over().await.unwrap_err();
    assert!(error.contains("A newer build wrote it."), "{error}");
    assert!(!machine.is_stopped());

    // Another build of the same version, which the service may run.
    let (machine, _) = Machine::with_node("linux").await;
    machine.harness.version(NEW).await;
    let error = machine.take_over().await.unwrap_err();
    assert!(error.contains("as another build"), "{error}");
    assert!(!machine.is_stopped());

    let (machine, _) = Machine::with_node("linux").await;
    std::fs::remove_dir_all(machine.program.with_file_name("client")).unwrap();
    let error = machine.take_over().await.unwrap_err();
    assert!(error.starts_with("There is no web app beside "), "{error}");
    assert!(!machine.is_stopped());

    let (mut machine, _) = Machine::with_node("linux").await;
    machine.service = machine.harness.inside(NEW).await;
    let error = machine.take_over().await.unwrap_err();
    assert!(error.starts_with("This session runs inside"), "{error}");
    assert!(!machine.is_stopped());

    let (mut machine, _) = Machine::with_node("linux").await;
    machine.service = machine.harness.version("1.2.2").await;
    let error = machine.take_over().await.unwrap_err();
    assert!(error.contains("--allow-downgrade"), "{error}");
    assert!(!machine.is_stopped());
}

#[tokio::test]
async fn installs_a_first_service_and_removes_it_again_when_it_does_not_run() {
    for platform in PLATFORMS {
        let machine = Machine::new(platform).await;
        let taken = machine.take_over().await.unwrap();
        assert!(!taken.was_installed);
        assert!(exists(&machine.unit_path()), "{platform}");

        let machine = Machine::new(platform).await;
        machine.made_up.starts.store(false, Ordering::SeqCst);
        let error = machine.take_over().await.unwrap_err();
        assert!(
            error.ends_with(" Everything is as it was before."),
            "{platform}: {error}"
        );
        assert!(!exists(&machine.unit_path()), "{platform}");
        assert!(!exists(&machine.harness.state_path), "{platform}");
        assert_eq!(database_text(&machine.state_dir), "old");

        let machine = Machine::new(platform).await;
        let _held = hold_server_ownership_lock(&runtime_state(&machine.state_dir)).unwrap();
        let error = machine.take_over().await.unwrap_err();
        assert!(error.ends_with(" Stop it, then retry."), "{error}");
        assert!(!exists(&machine.unit_path()));
    }
}

#[tokio::test]
async fn stops_and_starts_only_the_service_of_this_home() {
    for platform in PLATFORMS {
        let machine = Machine::new(platform).await;
        assert_eq!(machine.service.stop().await, Ok(false));
        assert_eq!(machine.service.start().await, Ok(None));

        machine.harness.service().await.installed().await;
        machine.harness.clear_commands();
        assert_eq!(machine.service.stop().await, Ok(true), "{platform}");
        assert!(machine.is_stopped(), "{platform}");
        if platform == "darwin" {
            let user = machine.service.0.context.user_id.unwrap();
            let print = format!("launchctl print gui/{user}/{BOOT_SERVICE_LAUNCHD_LABEL}");
            machine.harness.fail(&print);
        }
        machine.harness.clear_commands();
        assert_eq!(machine.service.start().await, Ok(Some(true)), "{platform}");
        assert!(is_start(machine.harness.commands().last().unwrap()));

        machine.harness.clear_commands();
        let other = ServiceOptions {
            base_dir: join_path(platform, &[&machine.harness.home, "other"]),
            ..machine.harness.options()
        };
        let other = machine.harness.service_with(other).await;
        assert_eq!(other.stop().await, Ok(false));
        assert_eq!(other.start().await, Ok(None));
        assert!(!machine.is_stopped());
    }
    let (machine, _) = Machine::with_node("linux").await;
    assert_eq!(machine.service.start().await, Ok(Some(false)));
}

#[tokio::test]
async fn waits_while_a_slow_first_start_reports_and_then_answers() {
    let (machine, _) = Machine::with_node("linux").await;
    machine.made_up.starts.store(false, Ordering::SeqCst);
    machine.made_up.progress_sleeps.store(300, Ordering::SeqCst);
    machine.made_up.answer_after.store(300, Ordering::SeqCst);
    machine.take_over().await.unwrap();
    assert_eq!(machine.made_up.slept.load(Ordering::SeqCst), 300);
}

#[tokio::test]
async fn gives_up_after_the_limit_once_the_new_server_stops_reporting() {
    let (machine, _) = Machine::with_node("linux").await;
    machine.made_up.starts.store(false, Ordering::SeqCst);
    machine.made_up.progress_sleeps.store(100, Ordering::SeqCst);
    let error = machine.take_over().await.unwrap_err();
    assert!(
        error.starts_with("The new server did not answer within two minutes."),
        "{error}"
    );
    assert_eq!(machine.made_up.slept.load(Ordering::SeqCst), 340);
}

#[tokio::test]
async fn gives_up_after_the_limit_when_the_new_server_ends() {
    let (machine, _) = Machine::with_node("linux").await;
    machine.made_up.starts.store(false, Ordering::SeqCst);
    machine.made_up.progress_sleeps.store(60, Ordering::SeqCst);
    machine
        .made_up
        .progress_removed_at
        .store(61, Ordering::SeqCst);
    let error = machine.take_over().await.unwrap_err();
    assert!(
        error.starts_with("The new server did not answer within two minutes."),
        "{error}"
    );
    assert_eq!(machine.made_up.slept.load(Ordering::SeqCst), 300);
}
