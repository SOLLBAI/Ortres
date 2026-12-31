#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

use ortres_provider::provider_acp_registry::server_acp_registry_support::AcpRegistryError;
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::{
    AcpSpawnInput, ResolvedAcpRegistryAgent,
};
use ortres_provider::server_harness_memory_limit::harness_memory_limit_bytes;
use pretty_assertions::assert_eq;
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
        let name = "T3_HARNESS_MEMORY_LIMIT_BYTES".to_owned();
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
    _folder: tempfile::TempDir,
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
    Fixture {
        host,
        _folder: folder,
    }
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

#[tokio::test]
async fn gives_changed_settings_a_new_adapter() {
    let fixture = fixture();
    let old = fixture.host.adapter(&instance(&["old"])).await;
    assert!(Arc::ptr_eq(
        &old,
        &fixture.host.adapter(&instance(&["old"])).await
    ));
    assert!(!Arc::ptr_eq(
        &old,
        &fixture.host.adapter(&instance(&["new"])).await
    ));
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
