//! A made-up home in a temporary folder. Nothing here is downloaded or started.

use std::collections::VecDeque;

use pretty_assertions::assert_eq;

use super::*;
use crate::cloud::service_protocol::{ServiceState, ServiceUpdateRecord};
use crate::node_calls::NodeCalls;
use crate::process_runner::ProcessRunOutput;
use crate::server_methods::{ServerMethods, ServerMethodsInput};
use crate::service_launcher::restore_marker_path::write_service_state;
use crate::service_launcher::trial::{Event, Machine, Outcome, go_on, prepared_path};

const OLD: &str = "1.1.0";
const NEW: &str = "1.2.0";
const WAIT: Duration = Duration::from_secs(30);

struct Home {
    _folder: tempfile::TempDir,
    base_dir: String,
    node: Arc<NodeCalls>,
    restart: Arc<Notify>,
}

impl Home {
    /// With an installed [`NEW`], and a server of [`OLD`].
    async fn new(is_supervised: bool) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let base_dir = folder.path().to_string_lossy().into_owned();
        let runtime = folder.path().join("runtime").join("versions").join(NEW);
        std::fs::create_dir_all(&runtime).unwrap();
        let program = format!("t3{}", std::env::consts::EXE_SUFFIX);
        std::fs::write(runtime.join(program), "").unwrap();
        std::fs::write(runtime.join(".install-complete"), format!("{NEW}\n")).unwrap();
        let userdata = folder.path().join("userdata");
        std::fs::create_dir(&userdata).unwrap();
        std::fs::write(userdata.join("statev2.sqlite"), "the database").unwrap();
        let state = ServiceState {
            protocol: 4,
            active_version: OLD.to_owned(),
            update: None,
        };
        let state_path = service_state_path(&base_dir);
        write_service_state(&state_path, &state).await.unwrap();
        let (node, restart) = (Arc::new(NodeCalls::default()), Arc::new(Notify::new()));
        let server = Server {
            db_path: userdata.join("statev2.sqlite").to_string_lossy().into(),
            base_dir: base_dir.clone(),
            mode: "web",
            version: OLD.to_owned(),
            is_supervised,
            space: BackupSpaceProbe {
                read_free_bytes: Some(Arc::new(|_| Box::pin(std::future::ready(Ok(u64::MAX))))),
                can_clone: None,
            },
            restart: Arc::clone(&restart),
        };
        node.answer_here(server.answer_here());
        Self {
            _folder: folder,
            base_dir,
            node,
            restart,
        }
    }

    async fn ask(&self, target_version: &str) -> Value {
        let facts = self.node.call("selfUpdateFacts", Value::Null, WAIT).await;
        let request = json!({
            "targetVersion": target_version,
            "dbPath": facts.unwrap()["dbPath"],
        });
        let answer = self.node.call("selfUpdateRequestLauncher", request, WAIT);
        answer.await.unwrap()
    }

    async fn update(&self) -> Option<ServiceUpdateRecord> {
        let state = read_service_state(&service_state_path(&self.base_dir)).await;
        state.unwrap().update
    }
}

struct Candidate<'a> {
    base_dir: String,
    says: Option<&'a str>,
    events: VecDeque<Event>,
}

impl Machine for Candidate<'_> {
    type Server = &'static str;

    fn start(&mut self, version: &str, _context: &str) -> Result<&'static str, String> {
        assert_eq!(version, NEW);
        if let Some(id) = self.says {
            std::fs::write(prepared_path(&self.base_dir), id).unwrap();
        }
        Ok("candidate")
    }

    async fn watch(&mut self, _: &mut &'static str, _: Duration) -> Event {
        self.events.pop_front().unwrap_or(Event::Elapsed)
    }

    async fn stop(&mut self, _: &'static str) {}

    async fn wait(&mut self, _: Duration) -> bool {
        true
    }

    async fn wait_for_space(&mut self) -> bool {
        true
    }

    fn log(&self, _: &str) {}
}

#[tokio::test]
async fn selects_the_update_and_ends_the_server() {
    let home = Home::new(true).await;
    let answer = home.ask(NEW).await;
    let Some(ServiceUpdateRecord::Pending(update)) = home.update().await else {
        panic!("no update is selected: {answer}");
    };
    assert_eq!(answer, json!({ "updateId": update.id }));
    assert_eq!(update.from_version, OLD);
    assert_eq!(update.target_version, NEW);
    tokio::time::timeout(WAIT, home.restart.notified())
        .await
        .unwrap();
    // Asked again before it has ended.
    let again = home.ask(NEW).await;
    assert_eq!(again["reason"], "Another server update is already pending.");
}

#[tokio::test]
async fn takes_a_request_through_commit_and_through_return() {
    for commit in [true, false] {
        let home = Home::new(true).await;
        let answer = home.ask(NEW).await;
        let Some(ServiceUpdateRecord::Pending(pending)) = home.update().await else {
            panic!("no update is selected: {answer}");
        };
        assert_eq!(answer, json!({ "updateId": pending.id }));
        let state = read_service_state(&service_state_path(&home.base_dir))
            .await
            .unwrap();
        let mut candidate = Candidate {
            base_dir: home.base_dir.clone(),
            says: commit.then_some(pending.id.as_str()),
            events: if commit {
                VecDeque::new()
            } else {
                VecDeque::from([Event::Ended(Some(1))])
            },
        };
        let outcome = go_on(
            &mut candidate,
            &home.base_dir,
            &state,
            &pending,
            LauncherSelectionOptions::default(),
        )
        .await
        .unwrap();
        let state = read_service_state(&service_state_path(&home.base_dir))
            .await
            .unwrap();
        if commit {
            assert!(matches!(outcome, Outcome::Committed("candidate")));
            assert_eq!(state.active_version, NEW);
            assert!(matches!(
                state.update,
                Some(ServiceUpdateRecord::Committed { .. })
            ));
        } else {
            assert!(matches!(outcome, Outcome::Returned));
            assert_eq!(state.active_version, OLD);
            assert!(matches!(
                state.update,
                Some(ServiceUpdateRecord::RolledBack { .. })
            ));
        }
        let database = Path::new(&home.base_dir)
            .join("userdata")
            .join("statev2.sqlite");
        assert_eq!(std::fs::read(database).unwrap(), b"the database".to_vec());
    }
}

#[tokio::test]
async fn says_why_it_selects_nothing() {
    for (is_supervised, target_version, reason) in [
        (false, NEW, "This server is not managed by the launcher."),
        (
            true,
            "1.3.0",
            "The requested target runtime is missing or incomplete.",
        ),
        (
            true,
            "1.0.0",
            "Remote updates must select a newer server version.",
        ),
    ] {
        let home = Home::new(is_supervised).await;
        let answer = home.ask(target_version).await;
        assert_eq!(answer["reason"], reason);
        assert_eq!(home.update().await, None);
    }
}

/// What a client reads when it asks a server that nothing would start again.
#[tokio::test]
async fn refuses_an_update_without_a_launcher() {
    let home = Home::new(false).await;
    let methods = ServerMethods::new(ServerMethodsInput {
        node: Arc::clone(&home.node),
        source_control: None,
        node_cwd: None,
        refuses_updates: true,
    });
    let input = json!({ "targetVersion": NEW });
    let refused = format!("{:?}", methods.ask_for_update(input).await.unwrap_err());
    assert!(
        refused.contains(
            "Remote updates require the Ortres background service. Run `t3 service install` on the server machine."
        ),
        "{refused}"
    );
    assert_eq!(home.update().await, None);
}

#[tokio::test]
async fn removes_a_runtime_that_no_update_uses_any_more() {
    let folder = tempfile::tempdir().unwrap();
    let versions = folder.path().join("runtime").join("versions");
    let long_ago = std::time::SystemTime::UNIX_EPOCH;
    for version in [OLD, NEW] {
        let runtime = versions.join(version);
        std::fs::create_dir_all(&runtime).unwrap();
        let installed = runtime.join(".install-complete");
        std::fs::write(&installed, format!("{version}\n")).unwrap();
        let installed = std::fs::File::options().write(true).open(installed);
        installed.unwrap().set_modified(long_ago).unwrap();
    }
    let host = SelfUpdateHost {
        platform: "darwin".to_owned(),
        arch: "arm64".to_owned(),
        executable_path: "/usr/local/bin/t3".to_owned(),
        home_dir: folder.path().to_string_lossy().into_owned(),
        environment: Default::default(),
        current_version: NEW.to_owned(),
    };
    // The list of processes and every other program answer nothing.
    let runner = PinnedRuntimeRunner::new(|_| {
        let output = ProcessRunOutput {
            stdout: "p42\nftxt\nn/bin/sh\n".to_owned(),
            stderr: String::new(),
            code: Some(0),
            timed_out: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: false,
            stderr_invalid_utf8: false,
        };
        std::future::ready(Ok(output)).boxed()
    });
    let base_dir = folder.path().to_string_lossy().into_owned();

    let mut pruning = prune(base_dir, true, host, runner);
    (&mut pruning.0).await.unwrap();

    assert!(!versions.join(OLD).exists());
    assert!(versions.join(NEW).exists());
}
