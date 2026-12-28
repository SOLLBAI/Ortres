//! What happens to an ACP agent when ortresd is killed, run with the built binary.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use futures::{SinkExt as _, StreamExt as _, future};
use ortres_protocol::{Client, ClientOptions, Subscription};
use serde_json::{Value, json};
use sysinfo::{Pid, ProcessesToUpdate, System};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::{Child, Command};
use tokio_tungstenite::tungstenite::{self, Message, client::IntoClientRequest as _};

/// The id of the first request on a connection; the others follow it.
const FIRST_REQUEST_ID: u64 = 1 << 30;

async fn soon<T>(task: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), task)
        .await
        .expect("the answer comes in time")
}

/// An agent that starts a job, opens one session and then ignores the end of its input.
fn write_agent(folder: &Path) -> Value {
    let reply = |index: u64, result: Value| json!({ "jsonrpc": "2.0", "id": FIRST_REQUEST_ID + index, "result": result });
    let replies = [
        reply(
            0,
            json!({ "protocolVersion": 1, "agentCapabilities": {}, "authMethods": [] }),
        ),
        reply(1, json!({ "sessionId": "native-session" })),
    ];
    let (pid, job) = (folder.join("pid"), folder.join("job"));
    let (command, script) = if cfg!(windows) {
        let replies = replies.map(|reply| format!("{reply}\n"));
        let script = format!(
            "const job = require('child_process').spawn(process.execPath, ['-e', 'setInterval(() => {{}}, 1000)'], {{ stdio: 'ignore' }});
require('fs').writeFileSync({}, String(job.pid));
require('fs').writeFileSync({}, String(process.pid));
const replies = {};
require('readline').createInterface({{ input: process.stdin }}).on('line', () => process.stdout.write(replies.shift() ?? ''));
setInterval(() => {{}}, 1000);",
            json!(job),
            json!(pid),
            json!(replies),
        );
        ("node", script)
    } else {
        let [first, second] = replies;
        let script = format!(
            "trap '' HUP PIPE\nsleep 600 </dev/null >/dev/null 2>&1 &\necho $! > '{}'\necho $$ > '{}'\nread -r line; printf '%s\\n' '{first}'\nread -r line; printf '%s\\n' '{second}'\nexec sleep 600\n",
            job.display(),
            pid.display()
        );
        ("sh", script)
    };
    let path = folder.join("agent.cjs");
    std::fs::write(&path, script).unwrap();
    json!({
        "distribution": "local",
        "spawn": { "command": command, "args": [path], "cwd": folder, "shell": false },
    })
}

fn is_running(pid: Pid) -> bool {
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).is_some()
}

async fn ended(pid: Pid) {
    while is_running(pid) {
        tokio::task::yield_now().await;
    }
}

async fn start_ortresd() -> (Child, Client) {
    let mut ortresd = Command::new(env!("CARGO_BIN_EXE_ortresd"))
        .arg("--attach")
        // The supervisor would end the agent by itself.
        .env_remove("T3_HARNESS_MEMORY_LIMIT_BYTES")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(ortresd.stdout.take().unwrap()).lines();
    let line = soon(lines.next_line()).await.unwrap().unwrap();
    let header: Value =
        serde_json::from_str(line.strip_prefix("ORTRESD_ATTACH ").unwrap()).unwrap();

    let url = header["ortresdUrl"].as_str().unwrap();
    let mut request = url.into_client_request().unwrap();
    let secret = header["secret"].as_str().unwrap().parse().unwrap();
    request.headers_mut().insert("x-ortres-sidecar", secret);
    let (socket, _) = soon(tokio_tungstenite::connect_async(request))
        .await
        .unwrap();
    let (outgoing, incoming) = socket.split();
    let incoming = incoming
        .filter_map(|message| {
            future::ready(match message {
                Ok(Message::Text(text)) => Some(text.as_str().to_owned()),
                _ => None,
            })
        })
        .boxed();
    let outgoing = outgoing.with(|text: String| {
        future::ready(Ok::<_, tungstenite::Error>(Message::Text(text.into())))
    });
    let (client, driver) = Client::connect(incoming, Box::pin(outgoing), ClientOptions::default());
    tokio::spawn(driver);
    (ortresd, client)
}

/// Opens a session and gives the pids of its agent and of the job that this one started. The
/// connection lasts as long as the stream.
async fn open_session(client: &Client, folder: &Path) -> (Subscription, [Pid; 2]) {
    let agent = write_agent(folder);
    let mut asked = client.subscribe(
        "internal.acpRegistry.connect",
        json!({
            "paths": {
                "cwd": folder,
                "baseDir": folder,
                "stateDir": folder.join("state"),
                "providerStatusCacheDir": folder.join("cache"),
                "attachmentsDir": folder.join("attachments"),
            },
            "selfInvocation": { "command": "/opt/ortres" },
            "legacySubagentThreadIds": [],
            "nativeEvents": false,
        }),
    );
    let opening = client.call(
        "internal.acpRegistry.openSession",
        json!({
            "instance": {
                "instanceId": "instance",
                "enabled": true,
                "config": { "source": "local", "commandPath": "/opt/ortres-test/agent" },
            },
            "input": {
                "threadId": "thread",
                "providerSessionId": "session",
                "modelSelection": { "instanceId": "instance", "model": "default" },
                "runtimePolicy": {
                    "runtimeMode": "approval-required",
                    "interactionMode": "default",
                    "cwd": folder,
                },
            },
        }),
    );
    let resolving = async {
        loop {
            let request = asked.next().await.unwrap().unwrap();
            if request["_tag"] == "Resolve" {
                let resolved = json!({ "id": request["id"], "agent": agent });
                let answer = client.call("internal.acpRegistry.resolved", resolved);
                return answer.await.unwrap();
            }
        }
    };
    let (opened, _) = soon(future::join(opening, resolving)).await;
    assert_eq!(opened.unwrap()["providerSessionId"], "session");
    let pids = ["pid", "job"].map(|name| {
        let pid = std::fs::read_to_string(folder.join(name)).unwrap();
        pid.trim().parse().unwrap()
    });
    (asked, pids)
}

#[tokio::test]
async fn an_agent_that_ignores_the_end_of_its_input_ends_with_a_killed_ortresd() {
    let folder = tempfile::tempdir().unwrap();
    let (mut ortresd, client) = start_ortresd().await;
    let (_asked, pids) = open_session(&client, folder.path()).await;
    assert!(pids.into_iter().all(is_running));
    let mut other = Command::new(if cfg!(windows) { "node" } else { "sh" })
        .args(if cfg!(windows) {
            ["-e", "setInterval(() => {}, 1000)"]
        } else {
            ["-c", "exec sleep 600"]
        })
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    soon(ortresd.kill()).await.unwrap();
    let ending = future::join_all(pids.map(ended));
    if tokio::time::timeout(Duration::from_secs(5), ending)
        .await
        .is_err()
    {
        let mut system = System::new();
        system.refresh_processes(ProcessesToUpdate::Some(&pids), true);
        let left = pids.map(|pid| system.process(pid).map(sysinfo::Process::kill));
        panic!("the agent or its job outlived ortresd: {left:?}");
    }
    assert!(other.try_wait().unwrap().is_none());
}
