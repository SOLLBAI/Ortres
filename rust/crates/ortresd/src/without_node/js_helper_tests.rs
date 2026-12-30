#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::future::ready;
use ortres_provider::provider_cursor::server_cursor_agent_sdk::CursorAgentSdkOpenInput;
use ortres_provider::server_acp_session_runtime::spawn::AcpProcessWatch;
use ortres_provider::server_sdk::MuseSdkHostOptions;
use ortres_provider::server_status::CommandResult;
use ortres_shared::agent_scope::AgentScope;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::orchestrator_runtime::{node_cursor, node_muse};
use crate::without_node::probe_commands;

fn environment(path: &str) -> Arc<Mutex<HashMap<String, String>>> {
    let variables = HashMap::from([("PATH".to_owned(), path.to_owned())]);
    Arc::new(Mutex::new(variables))
}

/// A computer on which nothing is on PATH.
pub(in crate::without_node) fn without_node() -> Arc<JsHelper> {
    let helper = JsHelper::with_file(FILE.into(), environment("/nowhere"), probe_commands::live());
    Arc::new(helper)
}

pub(in crate::without_node) fn refusal(sdk: Sdk) -> String {
    format!(
        "{} runs in Node.js, and node is not on PATH. Install Node.js 22.{} or newer, then retry.",
        sdk.label(),
        sdk.minimum().1
    )
}

/// This computer, with `file` as the helper.
pub(in crate::without_node) fn with_script(file: PathBuf) -> Arc<JsHelper> {
    let variables = std::env::vars().collect();
    let environment = Arc::new(Mutex::new(variables));
    Arc::new(JsHelper::with_file(
        file,
        environment,
        probe_commands::live(),
    ))
}

/// A computer whose `node` says `answer`, and how often it was asked.
pub(in crate::without_node) fn with_node(
    folder: &Path,
    answer: Result<&str, &str>,
) -> (Arc<JsHelper>, Arc<AtomicUsize>) {
    let file = folder.join(FILE);
    std::fs::write(&file, "").unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    let answer = answer.map(str::to_owned).map_err(str::to_owned);
    let commands = ProbeCommands {
        spawn_and_collect: Arc::new(move |program, args, _, _| {
            assert_eq!((program.as_str(), args[0].as_str()), ("node", "-p"));
            count.fetch_add(1, Ordering::SeqCst);
            let answer = answer.clone().map(|stdout| CommandResult {
                stdout,
                stderr: String::new(),
                code: 0,
            });
            ready(answer).boxed()
        }),
        ..probe_commands::live()
    };
    let helper = JsHelper::with_file(file, environment(""), commands);
    (Arc::new(helper), asked)
}

#[tokio::test]
async fn a_computer_without_node_is_told_which_one_to_install() {
    let helper = without_node();
    for sdk in [Sdk::Cursor, Sdk::Muse, Sdk::Speech, Sdk::Workflows] {
        assert_eq!(helper.worker(sdk).await, Err(refusal(sdk)));
        assert_eq!(helper.missing_node(sdk)().await, Some(refusal(sdk)));
    }
}

#[tokio::test]
async fn an_older_or_broken_node_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    for old in ["v18.19.0", "v22.12.9"] {
        let (helper, _) = with_node(folder.path(), Ok(&json!([old, "/node"]).to_string()));
        let expected = format!(
            "Muse Code needs Node.js 22.13 or newer, and node on PATH is {old}. Update Node.js, then retry."
        );
        assert_eq!(helper.worker(Sdk::Muse).await, Err(expected));
    }
    let broken = "Cursor runs in Node.js, and the node on PATH does not start. Install Node.js 22.13 or newer, then retry.";
    for answer in [Ok(""), Err("PermissionDenied: node")] {
        let (helper, _) = with_node(folder.path(), answer);
        assert_eq!(helper.worker(Sdk::Cursor).await, Err(broken.to_owned()));
    }
    assert!(is_new_enough("v22.13.0", MINIMUM));
    assert!(is_new_enough("v24.0.0-nightly20260101", MINIMUM));
    assert!(!is_new_enough("24", MINIMUM));
}

#[tokio::test]
async fn starts_the_helper_with_the_node_it_found() {
    let folder = tempfile::tempdir().unwrap();
    let node = folder.path().join("node.exe");
    std::fs::write(&node, "").unwrap();
    let node = node.to_string_lossy().into_owned();
    let answer = format!("Using a version manager\n{}\n", json!(["v22.13.0", node]));
    let (helper, asked) = with_node(folder.path(), Ok(&answer));
    let file = folder.path().join(FILE);
    for (sdk, name) in [(Sdk::Cursor, "cursor"), (Sdk::Muse, "muse")] {
        assert_eq!(Sdk::named(name), Some(sdk));
        let expected = SdkWorker {
            command: node.clone(),
            args: vec![file.to_string_lossy().into_owned(), name.to_owned()],
        };
        assert_eq!(helper.worker(sdk).await, Ok(expected));
    }
    let old = "Workflow code needs Node.js 22.18 or newer, and node on PATH is v22.13.0. Update Node.js, then retry.";
    assert_eq!(helper.worker(Sdk::Workflows).await, Err(old.to_owned()));
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    std::fs::remove_file(&file).unwrap();
    let lacks = "This installation of Ortres lacks ortres-js-helper.mjs, which runs Cursor. Install Ortres again.";
    assert_eq!(helper.worker(Sdk::Cursor).await, Err(lacks.to_owned()));
    // An uninstalled Node is not started again.
    std::fs::remove_file(&node).unwrap();
    assert!(helper.worker(Sdk::Cursor).await.is_err());
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

/// Answers the requests of both workers.
const WORKER: &str = r#"
import { createInterface } from "node:readline";
const lines = createInterface({ input: process.stdin });
lines.on("line", (line) => {
  const { type, id, hostId } = JSON.parse(line);
  const send = (message) => process.stdout.write(JSON.stringify(message) + "\n");
  if (type === "closeHost") send({ type: "closed", hostId });
  const result = type === "open" ? { agentId: process.argv[2], grantedCapabilities: [] } : null;
  send({ type: "response", id, ok: true, result });
  if (type === "close") process.exit(0);
});
lines.on("close", () => process.exit(0));
"#;

/// The processes that run, and how many there were.
#[derive(Default)]
struct Processes {
    running: AtomicUsize,
    started: AtomicUsize,
}

impl Processes {
    fn watch(self: &Arc<Self>) -> AcpProcessWatch {
        struct Running(Arc<Processes>);
        impl Drop for Running {
            fn drop(&mut self) {
                self.0.running.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let processes = Arc::clone(self);
        Arc::new(move |_| {
            processes.started.fetch_add(1, Ordering::SeqCst);
            processes.running.fetch_add(1, Ordering::SeqCst);
            Box::new(Running(Arc::clone(&processes))) as Box<dyn Send + Sync>
        })
    }

    fn seen(&self) -> (usize, usize) {
        let started = self.started.load(Ordering::SeqCst);
        (self.running.load(Ordering::SeqCst), started)
    }

    /// Muse's worker is told of from a task of its own.
    async fn until_none_runs(&self) {
        let ended = async {
            while self.running.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let ended = tokio::time::timeout(Duration::from_secs(20), ended);
        ended.await.expect("the worker still runs");
    }
}

#[tokio::test]
async fn a_node_process_lives_from_the_first_session_to_the_last() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join(FILE);
    std::fs::write(&file, WORKER).unwrap();
    let variables: HashMap<String, String> = std::env::vars().collect();
    let asked = Arc::new(AtomicUsize::new(0));
    let live = probe_commands::live();
    let commands = ProbeCommands {
        spawn_and_collect: {
            let (asked, run) = (Arc::clone(&asked), live.spawn_and_collect);
            Arc::new(move |program, args, environment, cwd| {
                asked.fetch_add(1, Ordering::SeqCst);
                run(program, args, environment, cwd)
            })
        },
        sleep: live.sleep,
    };
    let shared = Arc::new(Mutex::new(variables.clone()));
    let helper = Arc::new(JsHelper::with_file(file, shared, commands));

    let cursors = Arc::<Processes>::default();
    let runner = node_cursor::runner_over(
        helper.resolver(Sdk::Cursor),
        Arc::new(AgentScope),
        Some(cursors.watch()),
        variables.clone(),
        None,
    );
    let muses = Arc::<Processes>::default();
    let workers = node_muse::MuseWorkers::new(
        helper.resolver(Sdk::Muse),
        Arc::new(AgentScope),
        Some(muses.watch()),
        variables,
    );
    let make_host = node_muse::host_maker(&workers);
    assert_eq!((cursors.seen(), muses.seen()), ((0, 0), (0, 0)));
    assert_eq!(asked.load(Ordering::SeqCst), 0);

    let open = |thread: &str| {
        runner.open(CursorAgentSdkOpenInput {
            operation: "create".to_owned(),
            agent_id: None,
            store_cwd: None,
            options: json!({}),
            thread_id: thread.to_owned(),
            provider_session_id: format!("{thread}-session"),
        })
    };
    let (first, second) = (open("one").await.unwrap(), open("two").await.unwrap());
    assert_eq!(first.agent_id(), "cursor");
    assert_eq!(cursors.seen(), (1, 1));
    first.close().await.unwrap();
    assert_eq!(cursors.seen(), (1, 1));
    second.close().await.unwrap();
    cursors.until_none_runs().await;

    let host = || make_host(MuseSdkHostOptions::default(), Arc::new(|_| ()));
    let (first, second) = (host().await.unwrap(), host().await.unwrap());
    assert_eq!(muses.seen(), (1, 1));
    first.close().await.unwrap();
    assert_eq!(muses.seen(), (1, 1));
    second.close().await.unwrap();
    muses.until_none_runs().await;
    assert_eq!((cursors.seen(), muses.seen()), ((0, 1), (0, 1)));
}
