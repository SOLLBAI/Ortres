#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

use ortres_provider::provider_acp_registry::server_acp_registry_support::AcpRegistryError;
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::{
    AcpSpawnInput, ResolvedAcpRegistryAgent,
};
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2RuntimeRequestResponseInput,
    ProviderAdapterV2TurnInput, ProviderApprovalDecision,
};
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2EventStream;
use ortres_provider::server_harness_memory_limit::harness_memory_limit_bytes;
use pretty_assertions::{assert_eq, assert_ne};
use serde_json::json;

use super::*;

const NATIVE_SESSION: &str = "native-session";
/// The id of the first request on a connection; the others follow it.
const FIRST_REQUEST_ID: u64 = 1 << 30;

pub(crate) async fn soon<T>(task: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), task)
        .await
        .expect("the agent answers in time")
}

/// A script that appends its process id and arguments to `starts`, writes the next group of
/// frames for each line it reads, and never ends by itself.
pub(crate) fn write_agent(folder: &Path) -> AcpSpawnInput {
    let result = |index: u64, result: Value| json!({ "jsonrpc": "2.0", "id": FIRST_REQUEST_ID + index, "result": result });
    let update = json!({
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": "hello from the process" },
    });
    let permission = json!({
        "sessionId": NATIVE_SESSION,
        "toolCall": {
            "toolCallId": "tool-call-1",
            "title": "Terminal",
            "kind": "execute",
            "status": "pending",
        },
        "options": [
            { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" },
            { "optionId": "reject-once", "name": "Reject", "kind": "reject_once" },
        ],
    });
    let replies = [
        vec![result(
            0,
            json!({ "protocolVersion": 1, "agentCapabilities": {}, "authMethods": [] }),
        )],
        vec![result(1, json!({ "sessionId": NATIVE_SESSION }))],
        vec![
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": { "sessionId": NATIVE_SESSION, "update": update },
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session/request_permission",
                "params": permission,
            }),
        ],
        vec![result(2, json!({ "stopReason": "end_turn" }))],
    ]
    .map(|frames| -> String { frames.iter().map(|frame| format!("{frame}\n")).collect() });
    let starts = folder.join("starts");
    let (command, script) = if cfg!(windows) {
        let script = format!(
            "require('fs').appendFileSync({}, [process.pid, ...process.argv.slice(2)].join(' ') + '\\n');
const replies = {};
require('readline').createInterface({{ input: process.stdin }}).on('line', () => process.stdout.write(replies.shift() ?? ''));
setInterval(() => {{}}, 1000);",
            json!(starts),
            json!(replies),
        );
        ("node", script)
    } else {
        let answers: String = replies
            .iter()
            .map(|frames| format!("read -r line; printf '%s' '{frames}'\n"))
            .collect();
        let script = format!(
            "echo \"$$ $*\" >> '{}'\n{answers}exec sleep 600\n",
            starts.display()
        );
        ("sh", script)
    };
    let path = folder.join("agent.cjs");
    std::fs::write(&path, script).unwrap();
    AcpSpawnInput {
        command: command.to_owned(),
        args: vec![path.to_string_lossy().into_owned()],
        cwd: folder.to_string_lossy().into_owned(),
        env: None,
        extend_env: None,
        shell: Some(false),
    }
}

struct OneAgent(AcpSpawnInput);

impl AcpRegistryCatalog for OneAgent {
    fn resolve<'a>(
        &'a self,
        settings: &'a AcpRegistrySettings,
        _cwd: &'a str,
        _environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
        let mut spawn = self.0.clone();
        spawn.args.extend(settings.command_args.iter().cloned());
        let resolved = ResolvedAcpRegistryAgent {
            agent: None,
            distribution: "local".to_owned(),
            spawn,
        };
        std::future::ready(Ok(resolved)).boxed()
    }
}

/// The real host with a launcher that this test binary can use.
pub(crate) fn test_process_host() -> AcpProcessHost {
    let mut process = agent_process_host();
    assert_eq!(process.new_session.args, ["__new-session"]);
    assert_eq!(
        process.new_session.program,
        std::env::current_exe().unwrap().to_string_lossy()
    );
    // This test binary has no `__new-session`; util-linux `setsid` does the same.
    process.new_session = AcpNewSessionLauncher {
        program: "setsid".to_owned(),
        args: Vec::new(),
    };
    // The guard is this binary too, and it is not ortresd here.
    process.process_watch = None;
    // The supervisor that may run this test must not wrap the test's children.
    process.environment.remove("T3_RESOURCE_MONITOR_PATH");
    process
}

#[test]
fn a_memory_limit_finds_its_supervisor_without_node() {
    let limit = || {
        let name = "ORTRES_HARNESS_MEMORY_LIMIT_BYTES".to_owned();
        vec![(name, Some("1024".to_owned()))]
    };
    let own = Some("/opt/t3-resource-monitor".to_owned());
    let environment = agent_environment(limit(), Some(&own));
    let supervisor = environment.get("T3_RESOURCE_MONITOR_PATH");
    assert_eq!(supervisor, own.as_ref());
    assert_eq!(harness_memory_limit_bytes(&environment), 1_024);

    let mut given = limit();
    given.push((
        "T3_RESOURCE_MONITOR_PATH".to_owned(),
        Some("given".to_owned()),
    ));
    let environment = agent_environment(given, Some(&own));
    assert_eq!(environment["T3_RESOURCE_MONITOR_PATH"], "given");

    // Node has said all of it.
    let environment = agent_environment(limit(), None);
    assert_eq!(environment.len(), 1);
}

struct Fixture {
    host: AcpRegistryHost,
    folder: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name).to_string_lossy().into_owned();
    let process = test_process_host();
    let host = AcpRegistryHost::new(AcpRegistryHostInput {
        paths: ProviderHostPaths {
            cwd: path(""),
            base_dir: path(""),
            state_dir: path("state"),
            provider_status_cache_dir: path("cache"),
            attachments_dir: path("attachments"),
        },
        id_allocator: IdAllocatorV2::default(),
        mcp_sessions: ortres_provider::server_mcp_provider_sessions::make(),
        continuation_requests: Arc::new(|_| std::future::ready(()).boxed()),
        catalog: Arc::new(OneAgent(write_agent(folder.path()))),
        runtime_coordinator:
            ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::make(),
        native_events: None,
        self_invocation: SelfInvocation {
            command: "/opt/ortres".to_owned(),
            entrypoint: None,
        },
        process,
        session_runtimes: None,
    });
    Fixture { host, folder }
}

fn instance(command_args: &[&str]) -> AcpRegistryInstance {
    ProviderDriverCreateInput {
        instance_id: "instance".to_owned(),
        display_name: None,
        accent_color: None,
        environment: Vec::new(),
        enabled: true,
        config: serde_json::from_value(json!({
            "source": "local",
            "commandPath": "/opt/ortres-test/agent",
            "commandArgs": command_args,
        }))
        .unwrap(),
        inference_server_id: None,
    }
}

impl Fixture {
    fn policy(&self) -> Value {
        json!({
            "runtimeMode": "approval-required",
            "interactionMode": "default",
            "cwd": self.folder.path(),
        })
    }

    fn open_input(&self, id: &str) -> ProviderAdapterV2OpenSessionInput {
        serde_json::from_value(json!({
            "threadId": format!("thread-{id}"),
            "providerSessionId": id,
            "modelSelection": { "instanceId": "instance", "model": "default" },
            "runtimePolicy": self.policy(),
        }))
        .unwrap()
    }

    async fn open(&self, id: &str, command_args: &[&str]) -> AcpRegistrySession {
        soon(
            self.host
                .open_session(&instance(command_args), self.open_input(id)),
        )
        .await
        .unwrap()
    }

    /// The process id and the settings' arguments of each agent, in the order they started.
    fn starts(&self) -> Vec<(String, String)> {
        let starts = std::fs::read_to_string(self.folder.path().join("starts"));
        let starts = starts.unwrap_or_default();
        let lines = starts.lines().map(|line| line.split_once(' '));
        lines
            .zip(starts.lines())
            .map(|(split, line)| split.unwrap_or((line, "")))
            .map(|(pid, args)| (pid.to_owned(), args.to_owned()))
            .collect()
    }

    /// Runs a turn whose one tool call asks for permission, and gives its events.
    async fn run_turn(&self, session: &AcpRegistrySession) -> Vec<Value> {
        let id = session.provider_session_id();
        let selection = json!({ "instanceId": "instance", "model": "default" });
        let thread_input: ProviderAdapterV2EnsureThreadInput = serde_json::from_value(json!({
            "threadId": format!("thread-{id}"),
            "modelSelection": selection,
            "runtimePolicy": self.policy(),
        }))
        .unwrap();
        let mut events = session.events();
        let thread = soon(session.ensure_thread(thread_input)).await.unwrap();
        let turn: ProviderAdapterV2TurnInput = serde_json::from_value(json!({
            "appThread": { "id": format!("thread-{id}"), "title": "Thread" },
            "threadId": format!("thread-{id}"),
            "runId": "run",
            "runOrdinal": 1,
            "providerTurnOrdinal": 1,
            "attemptId": "attempt",
            "rootNodeId": "root-node",
            "providerThread": thread,
            "message": {
                "messageId": "message",
                "text": "Say hello",
                "attachments": [],
                "createdBy": "user",
                "creationSource": "web",
            },
            "modelSelection": selection,
            "runtimePolicy": self.policy(),
        }))
        .unwrap();
        soon(session.start_turn(turn)).await.unwrap();
        let mut seen = until(&mut events, |event| {
            event["type"] == "runtime_request.updated"
                && event["runtimeRequest"]["status"] == "pending"
        })
        .await;
        let request = &seen.last().unwrap()["runtimeRequest"]["id"];
        let response = ProviderAdapterV2RuntimeRequestResponseInput {
            request_id: request.as_str().unwrap().to_owned(),
            decision: Some(ProviderApprovalDecision::Accept),
            feedback: None,
            answers: None,
        };
        soon(session.respond_to_runtime_request(response))
            .await
            .unwrap();
        seen.extend(until(&mut events, |event| event["type"] == "turn.terminal").await);
        seen
    }
}

async fn until(
    events: &mut ProviderAdapterV2EventStream,
    matches: impl Fn(&Value) -> bool,
) -> Vec<Value> {
    let mut seen = Vec::new();
    loop {
        let event = soon(events.next()).await.expect("the session goes on");
        seen.push(serde_json::to_value(event.unwrap()).unwrap());
        if seen.last().is_some_and(&matches) {
            return seen;
        }
    }
}

fn assert_completed(events: &[Value]) {
    assert_eq!(events.last().unwrap()["status"], "completed");
    assert!(json!(events).to_string().contains("hello from the process"));
}

pub(crate) fn is_running(pid: &str) -> bool {
    if cfg!(windows) {
        let filter = format!("PID eq {pid}");
        let listed = std::process::Command::new("tasklist")
            .args(["/NH", "/FO", "CSV", "/FI", &filter])
            .output()
            .unwrap();
        String::from_utf8_lossy(&listed.stdout).contains(&format!("\"{pid}\""))
    } else {
        let probed = std::process::Command::new("sh")
            .args(["-c", "kill -0 \"$1\" 2>/dev/null", "alive", pid])
            .status();
        probed.unwrap().success()
    }
}

fn detail(result: Result<AcpRegistrySession, ProviderAdapterV2Error>) -> String {
    match result {
        Ok(_) => panic!("the session must not open"),
        Err(error) => error.to_string(),
    }
}

#[tokio::test]
async fn closes_one_of_two_sessions_and_the_other_goes_on() {
    let fixture = fixture();
    let first = fixture.open("first", &[]).await;
    assert_completed(&fixture.run_turn(&first).await);
    let second = fixture.open("second", &[]).await;
    let pids: Vec<String> = fixture.starts().into_iter().map(|(pid, _)| pid).collect();
    assert_eq!(pids.len(), 2);
    assert!(pids.iter().all(|pid| is_running(pid)));
    assert_eq!(
        detail(
            fixture
                .host
                .open_session(&instance(&[]), fixture.open_input("second"))
                .await
        ),
        "acpRegistry provider protocol error: session second is already open."
    );

    assert!(soon(fixture.host.close_session("first")).await);
    assert!(!is_running(&pids[0]), "closing waits for the process");
    assert!(!soon(fixture.host.close_session("first")).await);
    assert!(fixture.host.session("first").is_none());

    let held = fixture.host.session("second").unwrap();
    assert!(Arc::ptr_eq(&held, &second));
    assert_completed(&fixture.run_turn(&second).await);

    soon(fixture.host.close()).await;
    assert!(!is_running(&pids[1]));
    let refused = fixture
        .host
        .open_session(&instance(&[]), fixture.open_input("third"))
        .await;
    assert_eq!(
        detail(refused),
        "No running acpRegistry session owns this thread."
    );
    assert_eq!(fixture.starts().len(), 2);
}

#[tokio::test]
async fn gives_changed_settings_a_new_adapter_and_leaves_running_sessions_alone() {
    let fixture = fixture();
    let old = fixture.host.adapter(&instance(&["old"])).await;
    assert!(Arc::ptr_eq(
        &old,
        &fixture.host.adapter(&instance(&["old"])).await
    ));
    let first = fixture.open("first", &["old"]).await;
    let _second = fixture.open("second", &["new"]).await;
    assert!(!Arc::ptr_eq(
        &old,
        &fixture.host.adapter(&instance(&["new"])).await
    ));
    let starts = fixture.starts();
    assert_eq!((&*starts[0].1, &*starts[1].1), ("old", "new"));
    assert_ne!(starts[0].0, starts[1].0);
    assert_completed(&fixture.run_turn(&first).await);
    soon(fixture.host.close()).await;
    assert!(starts.iter().all(|(pid, _)| !is_running(pid)));
}

#[tokio::test]
async fn stops_a_session_that_is_still_opening() {
    let fixture = fixture();
    // The agent reads its first line and never answers it.
    let script = if cfg!(windows) {
        format!(
            "require('fs').appendFileSync({}, process.pid + '\\n'); setInterval(() => {{}}, 1000);",
            json!(fixture.folder.path().join("starts"))
        )
    } else {
        format!(
            "echo \"$$ \" >> '{}'\nexec sleep 600\n",
            fixture.folder.path().join("starts").display()
        )
    };
    std::fs::write(fixture.folder.path().join("agent.cjs"), script).unwrap();
    let settings = instance(&[]);
    let opening = fixture
        .host
        .open_session(&settings, fixture.open_input("first"));
    let closing = async {
        while fixture.starts().is_empty() {
            tokio::task::yield_now().await;
        }
        assert!(fixture.host.session("first").is_none());
        fixture.host.close().await;
    };
    let (opened, ()) = soon(async { tokio::join!(opening, closing) }).await;
    assert_eq!(
        detail(opened),
        "No running acpRegistry session owns this thread."
    );
    assert!(!is_running(&fixture.starts()[0].0));
}

#[test]
fn resolves_attachments_and_urls_for_the_adapter() {
    let folder = tempfile::tempdir().unwrap();
    let host = SessionHost {
        attachments_dir: folder.path().to_string_lossy().into_owned(),
    };
    let attachment = json!({
        "type": "file",
        "id": "thread-1b9d6bcd-bbfd-4b2d-9b5d-ab8dfbbd4bed",
        "name": "report.docx",
        "mimeType": "application/octet-stream",
        "sizeBytes": 1,
    });
    let path = host.resolve_attachment_path(&attachment).unwrap();
    assert!(Path::new(&path).starts_with(folder.path()));
    assert_eq!(host.resolve_attachment_path(&json!({})), None);
    assert_eq!(host.resolve_extracted_text_path(&path), None);
    assert_eq!(
        host.href("HTTPS://Example.com").as_deref(),
        Some("https://example.com/")
    );
    assert_eq!(host.href("not a url"), None);
}
