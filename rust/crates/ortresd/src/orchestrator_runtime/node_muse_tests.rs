use ortres_shared::agent_scope::AgentScope;
use pretty_assertions::assert_eq;

use super::super::node_cursor::SdkWorker;
use super::*;

/// Speaks the lines of `MuseSdkWorker.ts`: a command's method says what happens.
const WORKER: &str = r#"
const lines = require("node:readline").createInterface({ input: process.stdin });
const send = (message) => process.stdout.write(JSON.stringify(message) + "\n");
const asked = new Map();
lines.on("line", (line) => {
  const { type, id, hostId, options, method, params, ...rest } = JSON.parse(line);
  const answer = (result) => send({ type: "response", id, ok: true, result });
  const fail = (error) => send({ type: "response", id, ok: false, error });
  if (type === "serverResponse") return asked.get(id)(rest);
  if (type === "close") return answer(null), process.exit(0);
  if (type === "closeHost") return send({ type: "closed", hostId }), answer(null);
  if (type === "open") {
    if (options.binaryPath === "silent") return;
    if (options.binaryPath === "missing") return fail({ message: "spawn missing ENOENT" });
    send({ type: "notification", hostId: id, method: "early", params: { options } });
    return answer({ grantedCapabilities: ["sessionMcp"] });
  }
  if (method === "pid") return answer({ pid: process.pid, params, options });
  if (method === "gone") {
    return fail({ message: "No such session", code: -32004, kind: "sessionNotFound" });
  }
  if (method === "ask") {
    asked.set(7, answer);
    return send({ type: "serverRequest", hostId, id: 7, method: params.about });
  }
  if (method === "exit") {
    const exit = { hostId, code: 3, signal: null, stderrTail: ["last words"] };
    send({ type: "processExit", ...exit });
    send({ type: "exited", ...exit });
    return send({ type: "closed", hostId });
  }
  if (method === "die") process.exit(1);
});
lines.on("close", () => process.exit(0));
"#;

fn workers() -> Arc<MuseWorkers> {
    MuseWorkers::new(
        Arc::new(|| {
            let launch = SdkWorker {
                command: "node".to_owned(),
                args: vec!["-e".to_owned(), WORKER.to_owned()],
                env: std::collections::BTreeMap::new(),
            };
            ready(Ok(launch)).boxed()
        }),
        Arc::new(AgentScope),
        None,
        std::env::vars().collect(),
    )
}

async fn open(workers: &Arc<MuseWorkers>, binary_path: &str) -> Arc<dyn MuseHost> {
    let options = MuseSdkHostOptions {
        binary_path: binary_path.to_owned(),
        ..MuseSdkHostOptions::default()
    };
    let opened = open_host(Arc::clone(workers), options, Arc::new(|_| {}));
    opened.await.unwrap()
}

async fn pid(host: &Arc<dyn MuseHost>) -> Value {
    host.request("pid", json!({})).await.unwrap()["pid"].take()
}

async fn has_worker(workers: &MuseWorkers) -> bool {
    workers.current.lock().await.worker.is_some()
}

#[tokio::test]
async fn hosts_share_a_worker_that_ends_with_the_last_of_them() {
    let workers = workers();
    assert!(!has_worker(&workers).await);
    let (first, second) = (open(&workers, "muse").await, open(&workers, "muse").await);
    let shared = pid(&first).await;
    assert_eq!(pid(&second).await, shared);

    first.close().await.unwrap();
    first.close().await.unwrap();
    first.closed().await;
    assert_eq!(pid(&second).await, shared);
    let worker = workers.current.lock().await.worker.clone().unwrap();
    second.close().await.unwrap();
    assert!(!has_worker(&workers).await);
    assert!(!worker.child.is_running());

    let third = open(&workers, "muse").await;
    assert_ne!(pid(&third).await, shared);
    workers.close().await;
    third.closed().await;
    assert!(third.request("pid", json!({})).await.is_err());
    let refused = open_host(workers, MuseSdkHostOptions::default(), Arc::new(|_| {})).await;
    assert_eq!(refused.err().unwrap().cause, "The server is stopping.");
}

#[tokio::test]
async fn a_host_that_does_not_start_or_is_dropped_leaves_no_worker() {
    let workers = workers();
    let options = |binary_path: &str| MuseSdkHostOptions {
        binary_path: binary_path.to_owned(),
        ..MuseSdkHostOptions::default()
    };
    let missing = open_host(Arc::clone(&workers), options("missing"), Arc::new(|_| {})).await;
    assert_eq!(missing.err().unwrap().cause, "spawn missing ENOENT");
    assert!(!has_worker(&workers).await);

    let silent = open_host(Arc::clone(&workers), options("silent"), Arc::new(|_| {}));
    assert!(
        tokio::time::timeout(Duration::from_secs(2), silent)
            .await
            .is_err()
    );
    drop(open(&workers, "muse").await);
    tokio::time::timeout(Duration::from_secs(20), async {
        while has_worker(&workers).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn carries_calls_errors_notifications_and_server_requests() {
    let workers = workers();
    let (exits, mut exited) = mpsc::unbounded_channel();
    let options = MuseSdkHostOptions {
        binary_path: "muse".to_owned(),
        launch_args: Some(vec!["--flag".to_owned()]),
        environment: Some(HashMap::from([("NAME".to_owned(), "value".to_owned())])),
        ..MuseSdkHostOptions::default()
    };
    let on_exit: OnMuseProcessExit = Arc::new(move |exit| exits.send(exit).unwrap());
    let host = open_host(Arc::clone(&workers), options, on_exit);
    let host = host.await.unwrap();
    assert_eq!(host.granted_capabilities(), ["sessionMcp"]);

    let (heard, mut notifications) = mpsc::unbounded_channel();
    host.on_notification(Box::new(move |method, params| {
        heard.send((method, params)).unwrap();
    }));
    let sent = json!({ "options": {
        "binaryPath": "muse",
        "launchArgs": ["--flag"],
        "environment": { "NAME": "value" },
    } });
    assert_eq!(
        notifications.recv().await.unwrap(),
        ("early".to_owned(), sent)
    );

    let options = MuseCommandOptions {
        max_attempts: Some(1),
        command_id: Some("one".to_owned()),
    };
    let answer = host.command("pid", json!({ "a": 1 }), options).await;
    let answer = answer.unwrap();
    assert_eq!(answer["params"], json!({ "a": 1 }));
    assert_eq!(
        answer["options"],
        json!({ "commandId": "one", "maxAttempts": 1 })
    );
    let unnamed = host.command("pid", json!({}), MuseCommandOptions::default());
    assert!(unnamed.await.unwrap()["options"]["commandId"].is_string());
    let gone = host.request("gone", json!({})).await.unwrap_err();
    assert_eq!(
        (gone.message.as_str(), gone.code, gone.kind.as_deref()),
        ("No such session", Some(-32004), Some("sessionNotFound"))
    );

    host.on_server_request(Box::new(|method| match method {
        "approval/request" => Ok(json!({})),
        _ => Err("Unsupported".to_owned()),
    }));
    let ask = |about: &str| host.request("ask", json!({ "about": about }));
    assert_eq!(
        ask("approval/request").await.unwrap(),
        json!({ "result": {} })
    );
    assert_eq!(
        ask("other").await.unwrap(),
        json!({ "error": "Unsupported" })
    );

    let left = tokio::spawn(host.request("exit", json!({})));
    let exit = MuseProcessExit {
        code: Some(3),
        signal: None,
    };
    assert_eq!(exited.recv().await.unwrap(), exit);
    assert_eq!(host.exited().await, exit);
    host.closed().await;
    assert_eq!(host.stderr_tail(), ["last words"]);
    left.abort();
    host.close().await.unwrap();
    assert!(!has_worker(&workers).await);
}

#[tokio::test]
async fn a_dead_worker_closes_its_hosts_and_the_next_host_starts_another() {
    let workers = workers();
    let (first, second) = (open(&workers, "muse").await, open(&workers, "muse").await);
    let died = pid(&first).await;
    let error = first.request("die", json!({})).await.unwrap_err();
    assert_eq!(error.message, WORKER_ENDED);
    second.closed().await;
    let third = open(&workers, "muse").await;
    assert_ne!(pid(&third).await, died);
    first.close().await.unwrap();
    second.close().await.unwrap();
    assert!(pid(&third).await.is_number());
    third.close().await.unwrap();
    assert!(!has_worker(&workers).await);
}

#[test]
fn command_ids_are_uuid_v7_and_count_up_within_a_millisecond() {
    let ids = CommandIds::default();
    let first = ids.mint_at(0x0123_4567_89ab);
    assert_eq!(&first[..18], "01234567-89ab-7000");
    assert!(matches!(first.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
    // A clock that went back does not repeat an id.
    assert_eq!(&ids.mint_at(0x0123_4567_0000)[..18], "01234567-89ab-7001");
    *lock(&ids.0) = (0x0123_4567_89ab, 0x0fff);
    assert_eq!(&ids.mint_at(0x0123_4567_89ab)[..18], "01234567-89ac-7000");
}
