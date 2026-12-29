//! The service manager is the made-up machine of `plan_for_unit::harness`; nothing here asks this
//! system for a service.

use pretty_assertions::assert_eq;

use super::super::tests::invocation;
use super::*;
use crate::cloud::boot_service::boot_service_unit_path::BootServiceProblem;
use crate::cloud::boot_service::plan_for_unit::harness::{Harness, ServiceOptions, exists, read};

/// For what must neither start a program nor wait for a server.
struct Untouched;

impl System for Untouched {
    fn run(
        &self,
        input: ProcessRunInput,
    ) -> BoxFuture<'static, Result<ProcessRunOutput, ProcessRunError>> {
        panic!("ran {}", input.command);
    }

    fn sleep(&self, _: Duration) -> BoxFuture<'static, ()> {
        Box::pin(std::future::ready(()))
    }

    fn answers(&self, origin: &str) -> BoxFuture<'static, bool> {
        panic!("asked {origin}");
    }

    fn remove_later(&self, _: &Path) -> Result<(), String> {
        Ok(())
    }
}

fn machine_of(service: BootService) -> Machine {
    Machine {
        service,
        system: Arc::new(Untouched),
        program: PathBuf::from("/opt/ortres/ortresd"),
        signs_in: true,
    }
}

fn host() -> Host {
    Host::new(Vec::new(), "/home/user".to_owned(), "/".into())
}

async fn told_by(harness: &Harness, machine: &Machine, name: &str) -> Result<String, Failure> {
    let home = Home::at(Path::new(&harness.base_dir));
    answer(&invocation(&["service", name]), &host(), &home, machine).await
}

#[tokio::test]
async fn works_on_the_service_of_this_home() {
    let harness = Harness::linux();
    let machine = machine_of(harness.service().await);
    for name in ["stop", "start", "restart", "uninstall"] {
        let told = told_by(&harness, &machine, name).await.unwrap();
        assert_eq!(told, NOT_INSTALLED, "{name}");
    }
    let plan = machine.service.installed().await;

    let stopped = told_by(&harness, &machine, "stop").await.unwrap();
    assert!(stopped.starts_with("Stopped the Ortres service. Run `"));
    assert!(stopped.contains("service start"), "{stopped}");
    let expected = [
        ("start", "Started the Ortres service."),
        ("start", "The Ortres service is already running."),
        ("restart", "Restarted the Ortres service on t3@1.2.3."),
        ("uninstall", "Removed the Ortres service."),
    ];
    for (name, text) in expected {
        let told = told_by(&harness, &machine, name).await.unwrap();
        assert_eq!(told, text);
    }
    assert!(!exists(&plan.unit_path));
}

#[tokio::test]
async fn leaves_the_service_of_another_home_alone() {
    let harness = Harness::linux();
    let plan = harness.service().await.installed().await;
    harness.clear_commands();
    let base_dir = format!("{}/other", harness.home);
    let other = harness.service_with(ServiceOptions {
        base_dir: base_dir.clone(),
        ..harness.options()
    });
    let machine = machine_of(other.await);
    let cases = [
        ("stop", "stopped", "stop"),
        ("start", "started", "start"),
        ("restart", "restarted", "restart"),
        ("uninstall", "removed", "remove"),
    ];
    for (name, done, to_do) in cases {
        let told = told_by(&harness, &machine, name).await.unwrap();
        assert_eq!(told, other_home_text(&harness.base_dir, done, to_do));
    }
    let changes = harness.manager_commands();
    let is_change = |line: &&String| !line.contains(" is-");
    assert_eq!(changes.iter().find(is_change), None);
    assert!(exists(&plan.unit_path));
}

#[tokio::test]
async fn does_not_replace_a_service_while_it_can_sign_nobody_in() {
    let harness = Harness::linux();
    let mut machine = machine_of(harness.service().await);
    machine.signs_in = false;
    let Failure(error) = told_by(&harness, &machine, "install").await.unwrap_err();
    assert!(error.contains("cannot sign anybody in"), "{error}");
    assert_eq!(harness.manager_commands(), Vec::<String>::new());
    assert!(!exists(&format!("{}/service.env", harness.base_dir)));
}

#[tokio::test]
async fn an_installed_service_stays_as_it_is() {
    let harness = Harness::linux();
    let mut machine = machine_of(harness.service().await);
    machine.service.installed().await;
    machine.program = PathBuf::from(&harness.runtime.entry_path);
    harness.clear_commands();
    let told = told_by(&harness, &machine, "install").await.unwrap();
    let version = version();
    let program = &harness.runtime.entry_path;
    assert_eq!(
        told,
        format!("Ortres service is already installed with t3@{version} ({program}).")
    );
    let updated = told_by(&harness, &machine, "update").await.unwrap();
    assert_eq!(
        updated,
        format!(
            "`t3 service update` is deprecated: run `t3 update` to move to a newer release, or `t3 service install` to repair the service. Repairing now.\nOrtres service is already using t3@{version} ({program})."
        )
    );
    let commands = harness.manager_commands();
    assert!(!commands.iter().any(|line| line.contains(" stop ")));
}

#[tokio::test]
async fn a_new_service_keeps_to_this_machine_unless_it_was_told_otherwise() {
    let cases = [
        (None, "ORTRES_LAN=false\n"),
        (Some("# mine\nA=1\n\n"), "# mine\nA=1\nORTRES_LAN=false\n"),
        (Some("ORTRES_LAN=true"), "ORTRES_LAN=true"),
        (Some("ORTRES_HOST=::1\n"), "ORTRES_HOST=::1\n"),
    ];
    for (before, after) in cases {
        let folder = tempfile::tempdir().unwrap();
        let home = Home::at(&folder.path().join("home"));
        let path = home.base_dir.join(SERVICE_ENV_FILE);
        if let Some(before) = before {
            std::fs::create_dir(&home.base_dir).unwrap();
            std::fs::write(&path, before).unwrap();
        }
        keep_to_this_machine(&home).await.unwrap();
        assert_eq!(read(&path.to_string_lossy()), after);
    }
}

/// The cases of apps/server/src/cli/up.test.ts.
#[test]
fn rewrites_only_the_named_entries() {
    let before = "# my settings\nORTRES_PORT=4000\nexport ORTRES_LAN=0\nORTRES_LAN=1\n";
    assert_eq!(
        upsert_service_env(
            before,
            &[("ORTRES_LAN", Some("true")), ("ORTRES_HOST", None)]
        ),
        "# my settings\nORTRES_PORT=4000\nORTRES_LAN=true\n"
    );
    assert_eq!(
        upsert_service_env(before, &[("ORTRES_LAN", None)]),
        "# my settings\nORTRES_PORT=4000\n"
    );
    let closed = |before: &str| upsert_service_env(before, &[("ORTRES_LAN", Some("false"))]);
    assert_eq!(closed(""), "ORTRES_LAN=false\n");
    assert_eq!(
        closed("ORTRES_LAN=\"a\nb\"\nCUSTOM=\"x\nORTRES_LAN=y\"\nORTRES_LAN=true\n"),
        "ORTRES_LAN=false\nCUSTOM=\"x\nORTRES_LAN=y\"\n"
    );
    assert_eq!(
        closed("ORTRES_LAN=\u{a0}\"unused\nCUSTOM=keep\nEND=\"\nORTRES_LAN=true\n"),
        "ORTRES_LAN=false\nCUSTOM=keep\nEND=\"\n"
    );
    let long = format!("CUSTOM=\"{}\"\n", "\n".repeat(130_000));
    assert!(closed(&format!("{long}ORTRES_LAN=true\n")) == format!("{long}ORTRES_LAN=false\n"));
}

#[test]
fn shows_the_status_as_node_does() {
    let hints = Hints {
        install: "t3 service install".to_owned(),
        restart: "t3 service restart".to_owned(),
        update: "t3 update 1.3.0".to_owned(),
    };
    let text = |status: &BootServiceStatus| status_text(status, "1.2.3", &hints, None);
    let mut status = BootServiceStatus::default();
    assert_eq!(
        text(&status),
        "Ortres service\n  Status: unavailable on this machine\n  Supported on: Linux with systemd, macOS with launchd, Windows with Task Scheduler"
    );
    status.supported = true;
    assert_eq!(
        text(&status),
        "Ortres service\n  Status: not installed\n  Next: Run `t3 service install`."
    );
    status.installed = true;
    status.current = true;
    status.installed_version = Some("1.2.3".to_owned());
    status.unit_path = "/unit".to_owned();
    status.log_path = "/log".to_owned();
    assert_eq!(
        text(&status),
        "Ortres service\n  Status: installed · t3@1.2.3\n  Unit: /unit\n  Logs: /log"
    );
    status.current = false;
    status.problems = Some(vec![BootServiceProblem::RestartPending]);
    assert_eq!(
        text(&status),
        "Ortres service\n  Status: needs an update or repair\n  Unit: /unit\n  Logs: /log\n  [restart-pending] A newer version is installed but the service is still running the previous one. Run `t3 service restart` to switch.\n  Next: Run `t3 service install` to repair it."
    );
    status.problems = None;
    status.installed_version = Some("1.3.0".to_owned());
    assert_eq!(
        text(&status),
        "Ortres service\n  Status: installed · t3@1.3.0 (newer than this t3@1.2.3 CLI)\n  Unit: /unit\n  Logs: /log\n  Next: Run `t3 update 1.3.0` to match it, or pass `--allow-downgrade` to `t3 service install` explicitly."
    );
    status.other_base_dir = Some("/other".to_owned());
    assert_eq!(
        text(&status),
        "Ortres service\n  Status: installed for another T3 home\n  Base dir: /other\n  Next: Pass `--base-dir '/other'` to manage it."
    );
}
