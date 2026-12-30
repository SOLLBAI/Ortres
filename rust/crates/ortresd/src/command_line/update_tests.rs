//! Made-up releases on a server of this machine, and the made-up service manager of
//! `plan_for_unit::harness`. No test asks GitHub or a service of this machine, and none runs what it
//! downloads.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::{StatusCode, Uri};
use futures::future::BoxFuture;
use ortres_shared::cli_release::{cli_archive_file_name, cli_archive_platform_key};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::super::tests::refuses_as_node_does;
use super::*;
use crate::cloud::boot_service::boot_service_unit_path::BootService;
use crate::cloud::boot_service::plan_for_unit::harness::{Harness, exists, read};
use crate::cloud::boot_service::takeover::System;
use crate::cloud::service_protocol::ServiceState;
use crate::process_runner::{ProcessRunError, ProcessRunInput, ProcessRunOutput};
use crate::service_launcher::restore_marker_path::{terminal_update, write_service_state};

const OLD: &str = "1.2.3";
const NEW: &str = "1.2.4";
const RESTART: &str = "systemctl --user restart ortres.service";
const ARCHIVE: &[u8] = b"the archive of a release";

struct Site {
    origin: String,
    server: JoinHandle<()>,
    archives: Arc<AtomicUsize>,
}

impl Drop for Site {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn archive_name() -> String {
    let key = cli_archive_platform_key("linux", host_process::architecture());
    cli_archive_file_name(NEW, key.unwrap())
}

/// One draft, one nightly and [`NEW`]. `digest` is what the checksums say of its archive.
async fn site(digest: String) -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let archives = Arc::new(AtomicUsize::new(0));
    let served = Arc::clone(&archives);
    let index = json!([
        { "tag_name": "v9.0.0", "draft": true },
        { "tag_name": "not-a-version" },
        { "tag_name": "v1.3.0-nightly.20260101.1" },
        { "tag_name": format!("v{NEW}"), "draft": false },
        { "tag_name": "v1.2.0" },
    ]);
    let router = Router::new().fallback(move |uri: Uri| {
        let served = Arc::clone(&served);
        let answer = match uri.path() {
            "/index/1" => Some(index.to_string().into_bytes()),
            "/index/2" => Some(b"[]".to_vec()),
            path if path == format!("/v{NEW}/SHA256SUMS") => {
                Some(format!("{digest}  {}\n", archive_name()).into_bytes())
            }
            path if path == format!("/v{NEW}/{}", archive_name()) => {
                served.fetch_add(1, Ordering::SeqCst);
                Some(ARCHIVE.to_vec())
            }
            _ => None,
        };
        async move {
            match answer {
                Some(body) => (StatusCode::OK, body),
                None => (StatusCode::NOT_FOUND, Vec::new()),
            }
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Site {
        origin,
        server,
        archives,
    }
}

async fn good_site() -> Site {
    site(hex::encode(Sha256::digest(ARCHIVE))).await
}

fn output(code: i32, stdout: String) -> ProcessRunOutput {
    ProcessRunOutput {
        stdout,
        stderr: String::new(),
        code: Some(code),
        timed_out: false,
        stdout_truncated: false,
        stderr_truncated: false,
        stdout_invalid_utf8: false,
        stderr_invalid_utf8: false,
    }
}

/// Unpacks nothing but one file, and answers for the release as this program or as Node would.
fn made_up_runner(needs_node: bool) -> PinnedRuntimeRunner {
    PinnedRuntimeRunner::new(move |input| {
        let args: Vec<&str> = input.args.iter().map(String::as_str).collect();
        let output = match args[..] {
            ["-xf", archive, "-C", folder, ..] => {
                assert_eq!(std::fs::read(archive).unwrap(), ARCHIVE);
                // The launcher names it as the system of the test does.
                for name in ["t3", "t3.exe"] {
                    std::fs::write(Path::new(folder).join(name), "").unwrap();
                }
                output(0, String::new())
            }
            ["--without-node", ..] => output(i32::from(needs_node), String::new()),
            [
                "__service-preflight",
                "--database-path",
                _,
                "--launcher-protocol",
                protocol,
            ] => {
                let ready = json!({
                    "status": "ready",
                    "version": NEW,
                    "launcherProtocol": protocol.parse::<u32>().unwrap(),
                });
                output(0, ready.to_string())
            }
            _ => output(1, String::new()),
        };
        Box::pin(std::future::ready(Ok(output)))
    })
}

struct Quick;

impl System for Quick {
    fn run(
        &self,
        input: ProcessRunInput,
    ) -> BoxFuture<'static, Result<ProcessRunOutput, ProcessRunError>> {
        panic!("ran {}", input.command);
    }

    fn sleep(&self, _: Duration) -> BoxFuture<'static, ()> {
        Box::pin(tokio::time::sleep(Duration::from_millis(1)))
    }

    fn answers(&self, origin: &str) -> BoxFuture<'static, bool> {
        panic!("asked {origin}");
    }

    fn remove_later(&self, _: &Path) -> Result<(), String> {
        Ok(())
    }
}

struct Case {
    harness: Harness,
    home: Home,
    machine: Machine,
    site: Site,
    needs_node: bool,
}

impl Case {
    async fn with(harness: Harness, service: BootService, site: Site) -> Self {
        let home = Home::at(Path::new(&harness.base_dir));
        std::fs::create_dir_all(&home.state_dir).unwrap();
        std::fs::write(home.database(), "database").unwrap();
        let machine = Machine {
            service,
            system: Arc::new(Quick),
            program: harness.runtime.entry_path.clone().into(),
            signs_in: true,
        };
        harness.clear_commands();
        Self {
            harness,
            home,
            machine,
            site,
            needs_node: false,
        }
    }

    /// The service is this program.
    async fn new() -> Self {
        let harness = Harness::linux();
        let service = harness.service().await;
        service.installed().await;
        Self::with(harness, service, good_site().await).await
    }

    async fn without_service() -> Self {
        let harness = Harness::linux();
        let service = harness.service().await;
        Self::with(harness, service, good_site().await).await
    }

    fn update<'a>(&'a self, asked: Asked<'a>) -> Update<'a> {
        let index = format!("{}/index", self.site.origin);
        Update {
            asked,
            version: OLD.to_owned(),
            process: HostProcess {
                environment: HashMap::new(),
                platform: "linux".to_owned(),
                executable_path: self.harness.runtime.entry_path.clone(),
                arguments: Vec::new(),
                is_executable: true,
                invoked_as: format!("{}/nothing/t3", self.harness.home),
                working_directory: self.harness.home.clone(),
                home_directory: self.harness.home.clone(),
                version: OLD.to_owned(),
            },
            home: &self.home,
            machine: &self.machine,
            releases: Releases {
                index: Box::new(move |page| format!("{index}/{page}")),
                base_url: Some(self.site.origin.clone()),
                token: None,
                http: http_client(),
                runner: made_up_runner(self.needs_node),
                on_progress: None,
            },
            install_command: "t3 service install".to_owned(),
        }
    }

    async fn state(&self) -> ServiceState {
        read_service_state(&self.harness.state_path).await.unwrap()
    }

    /// What the launcher does once the service manager started it again.
    async fn launch(&self, status: &str, reason: Option<&str>) {
        loop {
            let state = self.state().await;
            if let Some(ServiceUpdateRecord::Pending(update)) = &state.update
                && self.commands().iter().any(|command| command == RESTART)
            {
                assert_eq!(update.from_version, OLD);
                assert_eq!(update.target_version, NEW);
                assert_eq!(update.db_path, self.home.database().to_string_lossy());
                let active_version = if status == "committed" { NEW } else { OLD };
                let next = ServiceState {
                    active_version: active_version.to_owned(),
                    update: Some(terminal_update(update, status, reason)),
                    ..state.clone()
                };
                write_service_state(&self.harness.state_path, &next)
                    .await
                    .unwrap();
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    fn commands(&self) -> Vec<String> {
        self.harness.manager_commands()
    }

    fn is_installed(&self) -> bool {
        let sentinel = format!(
            "{}/runtime/versions/{NEW}/.install-complete",
            self.harness.base_dir
        );
        exists(&sentinel) && read(&sentinel).trim() == NEW
    }

    fn is_restarted(&self) -> bool {
        self.commands()
            .iter()
            .any(|command| command.contains(" restart ") || command.contains(" stop "))
    }
}

fn newest() -> Asked<'static> {
    Asked {
        version: None,
        channel: None,
        allow_downgrade: false,
        yes: false,
    }
}

fn yes() -> Asked<'static> {
    Asked {
        yes: true,
        ..newest()
    }
}

fn exact(version: &str) -> Asked<'_> {
    Asked {
        version: Some(version),
        ..newest()
    }
}

/// What the command said and how it ended.
async fn run(update: Update<'_>, answers: Option<&[&str]>) -> (String, Result<(), Failure>) {
    let mut terminal = Terminal::answering(answers);
    let ended = update.run(&mut terminal).await;
    (terminal.said.unwrap().join("\n"), ended)
}

#[test]
fn refuses_what_node_refuses() {
    let golden: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/golden/command_line/update.json"
    ))
    .unwrap();
    refuses_as_node_does(&golden["parsed"]);
}

#[tokio::test]
async fn switches_the_service_once_it_proved_itself() {
    let case = Case::new().await;
    let ((said, ended), ()) = tokio::join!(
        run(case.update(newest()), Some(&["y"])),
        case.launch("committed", None)
    );
    assert_eq!(ended, Ok(()));
    assert!(case.is_installed());
    assert_eq!(case.state().await.active_version, NEW);
    assert!(said.contains("Updating Ortres 1.2.3 → 1.2.4"), "{said}");
    assert!(said.contains("Installed Ortres 1.2.4"), "{said}");
    assert!(
        said.contains("Background service restarted on 1.2.4"),
        "{said}"
    );
}

#[tokio::test]
async fn stays_on_the_old_version_when_the_service_went_back() {
    let case = Case::new().await;
    let ((said, ended), ()) = tokio::join!(
        run(case.update(yes()), None),
        case.launch("rolled-back", Some("candidate-exited:1"))
    );
    let Failure(error) = ended.unwrap_err();
    assert!(error.contains("(candidate-exited:1)"), "{error}");
    assert!(error.contains("went back to t3@1.2.3"), "{error}");
    assert_eq!(case.state().await.active_version, OLD);
    assert!(!said.contains("Installed Ortres"), "{said}");
}

#[tokio::test]
async fn leaves_the_service_alone_without_a_yes() {
    for answers in [None, Some(&["n"][..])] {
        let case = Case::new().await;
        let before = read(&case.harness.state_path);
        let (said, ended) = run(case.update(newest()), answers).await;
        assert_eq!(ended, Ok(()));
        assert!(case.is_installed());
        assert!(!case.is_restarted());
        assert_eq!(read(&case.harness.state_path), before);
        assert!(
            said.contains("still running 1.2.3. Run `t3 service install` with the new t3"),
            "{said}"
        );
        assert_eq!(said.contains("Rerun with --yes"), answers.is_none());
    }
}

#[tokio::test]
async fn hands_the_restart_over_from_inside_the_service() {
    let harness = Harness::linux();
    harness.service().await.installed().await;
    let inside = harness.inside(OLD).await;
    let case = Case::with(harness, inside, good_site().await).await;
    let (said, ended) = run(case.update(yes()), None).await;
    assert_eq!(ended, Ok(()));
    assert!(said.contains("outside this session"), "{said}");
    let state = case.state().await;
    assert_eq!(state.active_version, OLD);
    assert!(matches!(
        state.update,
        Some(ServiceUpdateRecord::Pending(_))
    ));
}

#[tokio::test]
async fn keeps_the_update_when_the_service_does_not_start_again() {
    let case = Case::new().await;
    case.harness.fail(RESTART);
    let (_, ended) = run(case.update(yes()), None).await;
    let Failure(error) = ended.unwrap_err();
    assert!(error.contains("did not start again"), "{error}");
    let state = case.state().await;
    assert!(matches!(
        state.update,
        Some(ServiceUpdateRecord::Pending(_))
    ));
}

#[tokio::test]
async fn refuses_a_release_that_still_needs_node() {
    let mut case = Case::new().await;
    case.needs_node = true;
    let before = read(&case.harness.state_path);
    let (_, ended) = run(case.update(yes()), None).await;
    let Failure(error) = ended.unwrap_err();
    assert!(error.contains("t3@1.2.4 still needs Node"), "{error}");
    assert!(!case.is_installed());
    assert!(!case.is_restarted());
    assert_eq!(read(&case.harness.state_path), before);
}

#[tokio::test]
async fn refuses_an_archive_that_is_not_the_published_one() {
    let mut case = Case::new().await;
    case.site = site("0".repeat(64)).await;
    let (_, ended) = run(case.update(yes()), None).await;
    let Failure(error) = ended.unwrap_err();
    assert!(error.contains("checksum"), "{error}");
    assert!(!case.is_installed());
    assert!(!case.is_restarted());
    assert_eq!(case.state().await.update, None);
}

#[tokio::test]
async fn refuses_versions_that_are_not_there_or_older() {
    let case = Case::new().await;
    for (version, expected) in [
        ("latest", "'latest' is not an exact t3 version."),
        (
            "1.2.2",
            "t3@1.2.2 is older than the installed 1.2.3. Pass --allow-downgrade to install it anyway.",
        ),
    ] {
        let (_, ended) = run(case.update(exact(version)), None).await;
        assert_eq!(ended, Err(Failure(expected.to_owned())));
    }
    let (_, ended) = run(case.update(exact("1.2.9")), None).await;
    let Failure(error) = ended.unwrap_err();
    assert!(error.starts_with("No release archive was published for t3@1.2.9"));
    let preview = Asked {
        channel: Some("preview"),
        ..newest()
    };
    let (_, ended) = run(case.update(preview), None).await;
    let Failure(error) = ended.unwrap_err();
    assert!(error.starts_with("No published preview release was found"));
    assert_eq!(case.site.archives.load(Ordering::SeqCst), 0);
    assert!(!case.is_restarted());
}

#[tokio::test]
async fn finds_the_newest_release_of_a_channel() {
    let case = Case::without_service().await;
    let update = case.update(newest());
    let newest = |channel| update.releases.newest(channel);
    assert_eq!(newest("stable").await.unwrap(), NEW);
    assert_eq!(newest("nightly").await.unwrap(), "1.3.0-nightly.20260101.1");
}

#[tokio::test]
async fn says_when_there_is_nothing_to_do() {
    let case = Case::new().await;
    let (said, ended) = run(case.update(exact(OLD)), None).await;
    assert_eq!(ended, Ok(()));
    let expected = "t3 and its background service are already on 1.2.3 (stable).";
    assert_eq!(said, expected);

    let case = Case::without_service().await;
    let (said, _) = run(case.update(exact(OLD)), None).await;
    assert_eq!(said, "t3 is already on 1.2.3 (stable).");
}

#[tokio::test]
async fn names_a_server_that_was_started_by_hand() {
    let case = Case::without_service().await;
    let running = json!({
        "version": 1,
        "pid": std::process::id(),
        "port": 1,
        "origin": "http://127.0.0.1:1",
        "startedAt": "2026-01-01T00:00:00.000Z",
    });
    std::fs::write(case.home.runtime_state(), running.to_string()).unwrap();
    let (said, ended) = run(case.update(newest()), None).await;
    assert_eq!(ended, Ok(()));
    assert!(case.is_installed());
    assert_eq!(case.site.archives.load(Ordering::SeqCst), 1);
    let expected = format!(
        "A server started by hand is still running at http://127.0.0.1:1 (pid {}). Stop it and start it again to pick up 1.2.4.",
        std::process::id()
    );
    assert!(said.contains(&expected), "{said}");
    assert!(!said.contains("Background service"), "{said}");
}

/// In a home of its own, with the PATH that the test gives.
#[test]
fn points_only_its_own_launcher_at_the_new_version() {
    let folder = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(folder.path()).unwrap();
    let root = root.to_string_lossy();
    let root = Path::new(root.strip_prefix(r"\\?\").unwrap_or(&root)).to_owned();
    let base_dir = root.join("home");
    let name = if cfg!(windows) { "t3.exe" } else { "t3" };
    let program = |version: &str| {
        let folder = base_dir.join("runtime").join("versions").join(version);
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join(name);
        std::fs::write(&program, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(&program, mode).unwrap();
        }
        program.to_string_lossy().into_owned()
    };
    let (old, new) = (program(OLD), program(NEW));
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let link = bin.join(if cfg!(windows) { "t3.cmd" } else { "t3" });
    write_launcher(&link, &bin, &old, cfg!(windows), false).unwrap();
    let before = std::fs::read_to_string(&link).unwrap();
    let process = |invoked_as: &str| HostProcess {
        environment: [("PATH".to_owned(), bin.to_string_lossy().into_owned())].into(),
        platform: host_process::platform().to_owned(),
        executable_path: invoked_as.to_owned(),
        arguments: Vec::new(),
        is_executable: true,
        invoked_as: invoked_as.to_owned(),
        working_directory: root.to_string_lossy().into_owned(),
        home_directory: root.to_string_lossy().into_owned(),
        version: OLD.to_owned(),
    };

    let elsewhere = root.join(name);
    std::fs::write(&elsewhere, "").unwrap();
    let elsewhere = process(&elsewhere.to_string_lossy());
    assert_eq!(repoint_launcher(&elsewhere, &base_dir, &new), Ok(None));
    assert_eq!(std::fs::read_to_string(&link).unwrap(), before);

    let repointed = repoint_launcher(&process(&old), &base_dir, &new).unwrap();
    assert_eq!(repointed, Some(link.to_string_lossy().into_owned()));
    let after = std::fs::read_to_string(&link).unwrap();
    assert_eq!(after, before.replace(OLD, NEW));
    let recorded = base_dir.join("runtime").join(PINNED_RUNTIME_LAUNCHERS_FILE);
    let recorded = std::fs::read_to_string(recorded).unwrap();
    assert!(recorded.contains(&*link.to_string_lossy()), "{recorded}");
}
