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
use crate::speech::native::{NativeModel, StartWorker, Worker};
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
            env: BTreeMap::new(),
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

/// The desktop app on a computer without Node: its runtime, here the `node` of this computer, runs
/// `file`.
pub(in crate::without_node) fn on_desktop_without_node(file: PathBuf) -> Arc<JsHelper> {
    let node = std::process::Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .unwrap();
    let mut variables: HashMap<String, String> = std::env::vars().collect();
    variables
        .retain(|name, _| !name.eq_ignore_ascii_case("PATH") && name != "ELECTRON_RUN_AS_NODE");
    variables.insert("PATH".to_owned(), "/nowhere".to_owned());
    let shared = Arc::new(Mutex::new(variables));
    let mut helper = JsHelper::with_file(file, shared, probe_commands::live());
    helper.fallback = Some(String::from_utf8_lossy(&node.stdout).trim().to_owned());
    Arc::new(helper)
}

/// Who was asked for its version, and with which `ELECTRON_RUN_AS_NODE`.
type Probes = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// The desktop app, whose runtime says `own`, on a computer whose `node` says `on_path`.
fn on_desktop(
    folder: &Path,
    on_path: Result<String, &str>,
    own: Result<String, &str>,
) -> (Arc<JsHelper>, Probes, String) {
    let file = folder.join(FILE);
    std::fs::write(&file, "").unwrap();
    let runtime = folder.join("Ortres");
    std::fs::write(&runtime, "").unwrap();
    let runtime = runtime.to_string_lossy().into_owned();
    let probes = Probes::default();
    let (asked, named) = (Arc::clone(&probes), runtime.clone());
    let on_path = on_path.map_err(str::to_owned);
    let own = own.map_err(str::to_owned);
    let commands = ProbeCommands {
        spawn_and_collect: Arc::new(move |program, _, environment, _| {
            let as_node = environment.get("ELECTRON_RUN_AS_NODE").cloned();
            asked.lock().unwrap().push((program.clone(), as_node));
            let answer = if program == "node" {
                on_path.clone()
            } else {
                assert_eq!(program, named);
                own.clone()
            };
            let answer = answer.map(|stdout| CommandResult {
                stdout,
                stderr: String::new(),
                code: 0,
            });
            ready(answer).boxed()
        }),
        ..probe_commands::live()
    };
    let mut helper = JsHelper::with_file(file, environment(""), commands);
    helper.fallback = Some(runtime.clone());
    (Arc::new(helper), probes, runtime)
}

fn says(version: &str, path: &str) -> String {
    json!([version, path]).to_string()
}

fn as_node() -> BTreeMap<String, String> {
    BTreeMap::from([("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned())])
}

#[tokio::test]
async fn the_desktop_runtime_stands_in_for_a_node_that_is_missing_or_does_not_start() {
    let folder = tempfile::tempdir().unwrap();
    for on_path in [Err("NotFound: node"), Ok(String::new())] {
        let own = says("v24.0.0", "/elsewhere");
        let (helper, probes, runtime) = on_desktop(folder.path(), on_path, Ok(own));
        for sdk in [Sdk::Cursor, Sdk::Muse, Sdk::Speech, Sdk::Workflows] {
            let worker = helper.worker(sdk).await.unwrap();
            // As the threads get it (`orchestrationSdkWorker`).
            let told = serde_json::from_value::<SdkWorker>(json!(worker));
            assert_eq!(told.unwrap(), worker);
            assert_eq!((&worker.command, worker.env), (&runtime, as_node()));
            assert_eq!(helper.missing_node(sdk)().await, None);
        }
        let probes = probes.lock().unwrap();
        let of_runtime: Vec<_> = probes.iter().filter(|(name, _)| *name == runtime).collect();
        // Asked once, and as a Node: otherwise it would open a window.
        assert_eq!(of_runtime, [&(runtime.clone(), Some("1".to_owned()))]);
        assert!(
            probes
                .iter()
                .all(|(name, as_node)| *name == runtime || as_node.is_none())
        );
        // Only the helper is told.
        assert!(!helper.environment().contains_key("ELECTRON_RUN_AS_NODE"));
    }
}

#[tokio::test]
async fn the_desktop_runtime_stands_in_for_a_node_that_is_too_old_for_the_sdk() {
    let folder = tempfile::tempdir().unwrap();
    let node = folder.path().join("node");
    std::fs::write(&node, "").unwrap();
    let node = node.to_string_lossy().into_owned();
    let on_path = says("v22.13.0", &node);
    let own = says("v24.0.0", "/elsewhere");
    let (helper, _, runtime) = on_desktop(folder.path(), Ok(on_path), Ok(own));
    let cursor = helper.worker(Sdk::Cursor).await.unwrap();
    assert_eq!(
        (cursor.command, cursor.env),
        (node.clone(), BTreeMap::new())
    );
    let workflows = helper.worker(Sdk::Workflows).await.unwrap();
    assert_eq!((workflows.command, workflows.env), (runtime, as_node()));
}

#[tokio::test]
async fn the_node_of_the_user_wins_when_it_is_new_enough() {
    let folder = tempfile::tempdir().unwrap();
    let on_path = says("v22.18.0", "/node");
    let own = says("v24.0.0", "/elsewhere");
    let (helper, probes, _) = on_desktop(folder.path(), Ok(on_path), Ok(own));
    for sdk in [Sdk::Cursor, Sdk::Muse, Sdk::Speech, Sdk::Workflows] {
        let worker = helper.worker(sdk).await.unwrap();
        assert_eq!(
            (worker.command.as_str(), worker.env),
            ("/node", BTreeMap::new())
        );
    }
    assert!(
        probes
            .lock()
            .unwrap()
            .iter()
            .all(|(name, _)| name == "node")
    );
}

#[tokio::test]
async fn a_desktop_runtime_that_will_not_do_leaves_the_words_about_node() {
    let folder = tempfile::tempdir().unwrap();
    let missing = "Workflow code runs in Node.js, and node is not on PATH. Install Node.js 22.18 or newer, then retry.";
    let old = "Workflow code needs Node.js 22.18 or newer, and node on PATH is v18.0.0. Update Node.js, then retry.";
    for (on_path, expected) in [
        (Err("NotFound: node"), missing),
        (Ok(says("v18.0.0", "/node")), old),
    ] {
        for own in [
            Err("PermissionDenied: Ortres"),
            Ok(String::new()),
            Ok(says("v22.17.0", "/elsewhere")),
        ] {
            let (helper, _, _) = on_desktop(folder.path(), on_path.clone(), own);
            assert_eq!(
                helper.worker(Sdk::Workflows).await,
                Err(expected.to_owned())
            );
        }
        // An AppImage whose mount is gone: nothing is started.
        let own = Ok(says("v24.0.0", "/elsewhere"));
        let (helper, probes, runtime) = on_desktop(folder.path(), on_path.clone(), own);
        std::fs::remove_file(&runtime).unwrap();
        assert_eq!(
            helper.worker(Sdk::Workflows).await,
            Err(expected.to_owned())
        );
        assert!(
            probes
                .lock()
                .unwrap()
                .iter()
                .all(|(name, _)| name == "node")
        );
    }
}

/// A launch whose Node needs a variable of its own.
fn marked(script: &str) -> SdkWorker {
    SdkWorker {
        command: "node".to_owned(),
        args: vec!["-e".to_owned(), script.to_owned()],
        env: BTreeMap::from([("SDK_MARK".to_owned(), "marked".to_owned())]),
    }
}

/// The stand-in worker, started by a Node that needs a variable of its own.
fn marked_worker(folder: &Path) -> node_cursor::ResolveSdkWorker {
    let file = folder.join(FILE);
    std::fs::write(&file, WORKER).unwrap();
    let file = file.to_string_lossy().into_owned();
    Arc::new(move || {
        let launch = SdkWorker {
            args: vec![file.clone(), "cursor".to_owned()],
            ..marked("")
        };
        ready(Ok(launch)).boxed()
    })
}

#[tokio::test]
async fn cursor_starts_with_the_environment_of_its_worker() {
    let folder = tempfile::tempdir().unwrap();
    let runner = node_cursor::runner_over(
        marked_worker(folder.path()),
        Arc::new(AgentScope),
        None,
        std::env::vars().collect(),
        None,
    );
    let session = runner
        .open(CursorAgentSdkOpenInput {
            operation: "create".to_owned(),
            agent_id: None,
            store_cwd: None,
            options: json!({}),
            thread_id: "one".to_owned(),
            provider_session_id: "one-session".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(session.agent_id(), "marked");
    session.close().await.unwrap();
}

#[tokio::test]
async fn muse_starts_with_the_environment_of_its_worker() {
    let folder = tempfile::tempdir().unwrap();
    let workers = node_muse::MuseWorkers::new(
        marked_worker(folder.path()),
        Arc::new(AgentScope),
        None,
        std::env::vars().collect(),
    );
    let host = node_muse::host_maker(&workers)(MuseSdkHostOptions::default(), Arc::new(|_| ()))
        .await
        .unwrap();
    assert_eq!(host.request("mark", json!({})).await.unwrap(), "marked");
    host.close().await.unwrap();
}

#[tokio::test]
async fn speech_starts_with_the_environment_of_its_worker() {
    let answers = r#"process.stdin.once("data", () => console.log(JSON.stringify(
        { type: "t3-speech-reply", ok: true, backend: process.env.SDK_MARK ?? "unmarked" })));
        process.stdin.on("end", () => process.exit(0));"#;
    let launch = marked(answers);
    let start: StartWorker = Arc::new(move |task| {
        ready(Worker::spawn(&launch, task).map_err(|error| error.to_string())).boxed()
    });
    let model = NativeModel::load(&start, "a.gguf", "cpu").await.unwrap();
    assert_eq!(model.backend, "marked");
    model.dispose().await;
}

/// Answers the requests of both workers.
const WORKER: &str = r#"
import { createInterface } from "node:readline";
const lines = createInterface({ input: process.stdin });
lines.on("line", (line) => {
  const { type, id, hostId, method } = JSON.parse(line);
  const mark = process.env.SDK_MARK;
  const send = (message) => process.stdout.write(JSON.stringify(message) + "\n");
  if (type === "closeHost") send({ type: "closed", hostId });
  const opened = { agentId: mark ?? process.argv[2], grantedCapabilities: [] };
  const result = method === "mark" ? mark : type === "open" ? opened : null;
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
