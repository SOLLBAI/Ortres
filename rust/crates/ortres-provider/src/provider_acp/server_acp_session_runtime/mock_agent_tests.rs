#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! The runtime against real agent processes: `apps/server/scripts/acp-mock-agent.ts`, and small
//! Node scripts.

use std::collections::HashSet;
use std::future::ready;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use futures::{FutureExt as _, StreamExt as _};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use tokio::sync::{Semaphore, SemaphorePermit, watch};
use tokio::task::JoinHandle;

use super::runtime::AcpSessionRuntime;
use super::runtime::tests::host;
use super::spawn::AcpProcessHost;
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpPromptOptions, AcpRuntime, AcpSessionRuntimeEvent,
};
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeOptions;
use crate::provider_acp::server_adapter::node_status::AcpDeferred;
use crate::provider_acp::server_adapter::{
    AcpClientInfo, AcpSessionRequestLogEvent, AcpSessionRequestStatus,
};
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use crate::server_acp_session_router::AcpError;

mod acp_runtime_cancel;
mod acp_runtime_events;
mod acp_runtime_load;
mod acp_runtime_startup;

/// A checkout with `node_modules`, whose mock agent these cases run with `node`.
const NODE_CHECKOUT_ENV: &str = "ORTRES_NODE_CHECKOUT";
/// Each test starts Node processes that load much code; more of them only wait for each other.
static RUNNING: Semaphore = Semaphore::const_new(6);

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), future)
        .await
        .expect("the runtime did not get there in time")
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap()
}

/// `process.execPath`.
fn node() -> Option<&'static str> {
    static NODE: OnceLock<Option<String>> = OnceLock::new();
    NODE.get_or_init(|| {
        let output = std::process::Command::new("node")
            .args(["-p", "process.execPath"])
            .output();
        let path = String::from_utf8(output.ok()?.stdout).ok()?;
        Some(path.trim().to_owned()).filter(|path| !path.is_empty())
    })
    .as_deref()
}

/// The agent processes of one test. Each writes a file named by its pid, with its working
/// directory, before it runs anything else.
struct Agents {
    directory: TempDir,
    node: &'static str,
    script: Vec<String>,
    host: AcpProcessHost,
    _running: SemaphorePermit<'static>,
}

impl Agents {
    async fn running(script: Vec<String>) -> Option<Self> {
        let Some(node) = node() else {
            eprintln!("SKIPPED: this needs node");
            return None;
        };
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("processes")).unwrap();
        std::fs::write(
            directory.path().join("record.cjs"),
            r#"require("node:fs").writeFileSync(require("node:path").join(__dirname, "processes", String(process.pid)), process.cwd());"#,
        )
        .unwrap();
        Some(Self {
            directory,
            node,
            script,
            host: host(),
            _running: RUNNING.acquire().await.unwrap(),
        })
    }

    /// `mockRuntimeOptions`' agent.
    async fn mock() -> Option<Self> {
        let Ok(checkout) = std::env::var(NODE_CHECKOUT_ENV) else {
            eprintln!(
                "SKIPPED: set {NODE_CHECKOUT_ENV} to a checkout with node_modules to run this"
            );
            return None;
        };
        let agent = format!("{checkout}/apps/server/scripts/acp-mock-agent.ts");
        Self::running(vec![agent]).await
    }

    /// `node -e script`.
    async fn scripted(script: &str) -> Option<Self> {
        Self::running(vec!["-e".to_owned(), script.to_owned()]).await
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    /// With `env`, that is the whole environment of the agent, as in TypeScript.
    fn options(&self, env: &[(&str, &str)]) -> AcpSessionRuntimeOptions {
        let mut args = vec![
            "--require".to_owned(),
            self.path("record.cjs").to_string_lossy().into_owned(),
        ];
        args.extend(self.script.iter().cloned());
        let env = env
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_owned()));
        AcpSessionRuntimeOptions {
            auth_method_id: Some("test".to_owned()),
            ..AcpSessionRuntimeOptions::new(
                AcpSpawnInput {
                    command: self.node.to_owned(),
                    args,
                    cwd: self.directory.path().to_string_lossy().into_owned(),
                    env: (env.len() > 0).then(|| env.collect()),
                    extend_env: None,
                    shell: None,
                },
                AcpClientInfo {
                    name: "t3-test".to_owned(),
                    title: None,
                    version: "0.0.0".to_owned(),
                },
            )
        }
    }

    async fn make(&self, options: AcpSessionRuntimeOptions) -> AcpSessionRuntime {
        within(AcpSessionRuntime::make(options, &self.host))
            .await
            .unwrap()
    }

    /// `make` with only an environment, and `start`.
    async fn started(&self, env: &[(&str, &str)]) -> AcpSessionRuntime {
        let runtime = self.make(self.options(env)).await;
        within(runtime.start()).await.unwrap();
        runtime
    }

    /// The pid and the working directory of every process started so far.
    fn processes(&self) -> Vec<(String, PathBuf)> {
        std::fs::read_dir(self.path("processes"))
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let cwd = std::fs::read_to_string(entry.path()).unwrap();
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    PathBuf::from(cwd),
                )
            })
            .collect()
    }

    /// Ends the runtime; no process of this test may be left.
    async fn close(&self, runtime: &AcpSessionRuntime) {
        within(runtime.dispose()).await;
        self.all_ended().await;
    }

    async fn all_ended(&self) {
        let pids: Vec<_> = self.processes().into_iter().map(|(pid, _)| pid).collect();
        within(async {
            while any_alive(&pids).await {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }
}

async fn any_alive(pids: &[String]) -> bool {
    if cfg!(windows) {
        let listed = Command::new("tasklist")
            .args(["/NH", "/FO", "CSV"])
            .output()
            .await
            .unwrap();
        let listed = String::from_utf8_lossy(&listed.stdout);
        let running: HashSet<_> = listed
            .lines()
            .filter_map(|line| line.split("\",\"").nth(1))
            .collect();
        assert!(!running.is_empty(), "tasklist listed nothing: {listed}");
        return pids.iter().any(|pid| running.contains(pid.as_str()));
    }
    for pid in pids {
        let probe = Command::new("/bin/sh")
            .args(["-c", "kill -s 0 -- \"$1\" 2>/dev/null", "t3-test", pid])
            .status();
        if probe.await.unwrap().success() {
            return true;
        }
    }
    false
}

/// What `requestLogger` got.
#[derive(Clone, Default)]
struct Requests(Arc<Mutex<Vec<AcpSessionRequestLogEvent>>>);

impl Requests {
    fn of(options: &mut AcpSessionRuntimeOptions) -> Self {
        let requests = Self::default();
        let sink = requests.clone();
        options.request_logger = Some(Arc::new(move |event| {
            locked(&sink.0).push(event);
            ready(()).boxed()
        }));
        requests
    }

    fn methods(&self, status: AcpSessionRequestStatus) -> Vec<String> {
        locked(&self.0)
            .iter()
            .filter(|event| event.status == status)
            .map(|event| event.method.clone())
            .collect()
    }

    fn started(&self) -> Vec<String> {
        self.methods(AcpSessionRequestStatus::Started)
    }

    /// The payload of the first request of this method.
    fn payload(&self, method: &str) -> Value {
        locked(&self.0)
            .iter()
            .find(|event| {
                event.method == method && event.status == AcpSessionRequestStatus::Started
            })
            .unwrap_or_else(|| panic!("no {method} was sent"))
            .payload
            .clone()
    }
}

/// Reads a runtime's events to its end, and acknowledges every drain.
struct Events(watch::Receiver<Vec<Value>>);

impl Events {
    fn of(runtime: &AcpSessionRuntime) -> Self {
        let (seen, receiver) = watch::channel(Vec::new());
        let mut events = runtime.get_events();
        tokio::spawn(async move {
            while let Some(event) = events.next().await {
                match event {
                    AcpSessionRuntimeEvent::Parsed(event) => {
                        seen.send_modify(|seen| seen.push(event.to_json()));
                    }
                    AcpSessionRuntimeEvent::EventStreamBarrier { acknowledge } => {
                        acknowledge.succeed(());
                    }
                    AcpSessionRuntimeEvent::ConnectionTerminated { .. }
                    | AcpSessionRuntimeEvent::SessionSetupAdopted { .. } => {}
                }
            }
        });
        Self(receiver)
    }

    fn all(&self) -> Vec<Value> {
        self.0.borrow().clone()
    }

    async fn until(&self, wanted: impl Fn(&Value) -> bool) {
        let mut seen = self.0.clone();
        within(seen.wait_for(|seen| seen.iter().any(&wanted)))
            .await
            .expect("the events ended");
    }
}

fn tags(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| event["_tag"].as_str().unwrap())
        .collect()
}

/// The error of the first `ConnectionTerminated` event.
async fn terminated(runtime: &AcpSessionRuntime) -> AcpError {
    let mut events = runtime.get_events().filter_map(|event| {
        ready(match event {
            AcpSessionRuntimeEvent::ConnectionTerminated { error } => Some(error),
            _ => None,
        })
    });
    within(events.next()).await.expect("the events ended")
}

fn text_prompt(text: &str) -> Value {
    json!({ "prompt": [{ "type": "text", "text": text }] })
}

fn start_prompt(
    runtime: &AcpSessionRuntime,
    text: &str,
    dispatched: Option<&AcpDeferred>,
) -> JoinHandle<Result<Value, AcpError>> {
    tokio::spawn(runtime.prompt(
        text_prompt(text),
        AcpPromptOptions {
            dispatched: dispatched.cloned(),
            released: None,
        },
    ))
}

async fn prompt(runtime: &AcpSessionRuntime, text: &str) -> Result<Value, AcpError> {
    within(runtime.prompt(text_prompt(text), AcpPromptOptions::default())).await
}

/// The messages the mock agent wrote to `T3_ACP_REQUEST_LOG_PATH`, in the order it read them.
fn received(request_log: &Path) -> Vec<Value> {
    std::fs::read_to_string(request_log)
        .unwrap()
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
