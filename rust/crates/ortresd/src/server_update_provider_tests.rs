use crate::node_calls::test_link::FakeLink as _;
use futures::StreamExt as _;
use ortres_protocol::Exit;
use pretty_assertions::assert_eq;
use tokio::sync::mpsc;

use super::*;

/// A Node that answers each request with what `answer` says, and reports the requests.
fn node(
    answer: impl Fn(&str, &Value) -> Option<Exit> + Send + 'static,
) -> (Arc<NodeCalls>, mpsc::UnboundedReceiver<Value>) {
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let answers = Arc::clone(&node);
    let (tell, told) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let tag = request["tag"].as_str().unwrap().to_owned();
                if let Some(exit) = answer(&tag, &request["payload"]) {
                    answers.answer(request["id"].as_u64().unwrap(), exit);
                }
                let _ = tell.send(request);
            }
        }
    });
    (node, told)
}

/// Takes a new subscription, which loses what waits on the one before, and reports the next
/// FINISH after answering it with `answer`.
async fn reconnected(node: &Arc<NodeCalls>, answer: Value) -> Value {
    let mut requests = node.subscribe();
    loop {
        let batch = requests.next().await.unwrap().unwrap();
        if let Some(request) = batch.into_iter().find(|request| request["tag"] == FINISH) {
            node.answer(request["id"].as_u64().unwrap(), Exit::Success(answer));
            return request["payload"].clone();
        }
    }
}

/// `updates` that sends a lost FINISH again at once.
fn quick(calls: Arc<NodeCalls>) -> Arc<Updates> {
    let mut host = Arc::into_inner(updates(calls)).unwrap();
    host.finish_again_every = Duration::from_millis(10);
    Arc::new(host)
}

fn input() -> Value {
    json!({ "provider": "codex" })
}

#[tokio::test]
async fn answers_what_node_ended_the_update_with_and_hands_nothing_to_run() {
    let (calls, _told) = node(|_, _| Some(Exit::Success(json!({ "providers": [1] }))));
    let answer = updates(calls).update(input()).await;
    assert_eq!(answer, Ok(json!({ "providers": [1] })));

    let failed = json!({ "failed": { "provider": "codex", "reason": "No." } });
    let (calls, _told) = node(move |_, _| Some(Exit::Success(failed.clone())));
    let answer = updates(calls).update(input()).await;
    assert_eq!(answer, Err(update_error("codex", "No.")));
}

#[tokio::test]
async fn hands_the_update_back_when_node_does_not_take_it_up() {
    let without_node = updates(Arc::new(NodeCalls::default()));
    assert_eq!(
        without_node.update(input()).await,
        Err(hand_back_because(HandBack::NodeCall))
    );

    let (calls, _told) = node(|_, _| Some(Exit::Success(json!({ "unsupported": true }))));
    assert_eq!(
        updates(calls).update(input()).await,
        Err(hand_back_because(HandBack::Unsupported))
    );
}

#[tokio::test]
async fn ends_nodes_update_when_the_connection_is_lost_while_it_starts() {
    let (calls, mut told) = node(|_, _| None);
    let host = quick(Arc::clone(&calls));
    let update = tokio::spawn(outlive(host, input()));
    assert_eq!(told.recv().await.unwrap()["tag"], START);
    let finish = reconnected(&calls, json!({ "stopped": true }));
    let finish = tokio::time::timeout(Duration::from_secs(10), finish);
    assert_eq!(finish.await.unwrap()["error"], STOPPED);
    assert_eq!(update.await.unwrap(), Err(update_error("codex", STOPPED)));
}

#[cfg(unix)]
mod program {
    use std::path::Path;

    use pretty_assertions::assert_eq;

    use super::*;

    fn stopped() -> Failure {
        update_error("codex", STOPPED)
    }

    fn run(folder: &Path, script: &str) -> Value {
        json!({ "run": {
            "executable": "fake-installer",
            "lockKey": "fake",
            "command": "/bin/sh",
            "args": ["-c", script],
            "shell": false,
            "env": { "FAKE_HOME": folder },
        } })
    }

    fn node_running(run: Value) -> (Arc<NodeCalls>, mpsc::UnboundedReceiver<Value>) {
        node(move |tag, _| {
            Some(Exit::Success(match tag {
                START => run.clone(),
                FINISH => json!({ "providers": [] }),
                _ => json!(true),
            }))
        })
    }

    async fn finished(told: &mut mpsc::UnboundedReceiver<Value>) -> Value {
        loop {
            let request = told.recv().await.unwrap();
            if request["tag"] == FINISH {
                return request["payload"].clone();
            }
        }
    }

    #[tokio::test]
    async fn runs_the_program_with_only_the_environment_node_sent() {
        let folder = tempfile::tempdir().unwrap();
        let script =
            r#"printf '%s|%s|%s' "$FAKE_HOME" "${HOME-unset}" "$PWD"; echo error >&2; exit 3"#;
        let mut plan = run(folder.path(), script);
        plan["run"]["cwd"] = json!("/usr");
        let (calls, mut told) = node_running(plan);
        let answer = updates(calls).update(input()).await;
        assert_eq!(answer, Ok(json!({ "providers": [] })));
        let result = finished(&mut told).await["result"].take();
        assert_eq!(
            result,
            json!({
                "stdout": format!("{}|unset|/usr", folder.path().display()),
                "stderr": "error\n",
                "exitCode": 3,
                "stdoutTruncated": false,
                "stderrTruncated": false,
            })
        );
    }

    #[tokio::test]
    async fn says_why_the_program_did_not_start() {
        let folder = tempfile::tempdir().unwrap();
        let mut plan = run(folder.path(), "");
        plan["run"]["command"] = json!(folder.path().join("missing"));
        let (calls, mut told) = node_running(plan);
        updates(calls).update(input()).await.unwrap();
        let error = finished(&mut told).await["error"].take();
        let error = error.as_str().unwrap();
        assert!(
            error.starts_with("Failed to run update command fake-installer: "),
            "{error}"
        );
    }

    #[tokio::test]
    async fn finishes_the_program_when_the_caller_goes_away() {
        let folder = tempfile::tempdir().unwrap();
        // It waits for the file, so it still runs when the caller goes.
        let script = r#"echo started; while [ ! -e "$FAKE_HOME/go" ]; do /bin/sleep 0.02; done"#;
        let (calls, mut told) = node_running(run(folder.path(), script));
        let host = updates(calls);
        let caller = tokio::spawn(outlive(host, input()));
        // The first progress line shows that the program runs.
        loop {
            let request = told.recv().await.unwrap();
            if request["payload"]["line"] == "started" {
                break;
            }
        }
        caller.abort();
        let _ = caller.await;
        std::fs::write(folder.path().join("go"), "").unwrap();
        let result = finished(&mut told).await["result"].take();
        assert_eq!(result["exitCode"], 0);
    }

    /// The program still runs when it says `started`.
    async fn started(told: &mut mpsc::UnboundedReceiver<Value>) {
        while told.recv().await.unwrap()["payload"]["line"] != "started" {}
    }

    fn running(pid: &str) -> bool {
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", pid])
            .status();
        status.unwrap().success()
    }

    #[tokio::test]
    async fn ends_the_program_and_what_it_started_when_ortresd_stops() {
        let folder = tempfile::tempdir().unwrap();
        let script = r#"/bin/sleep 60 & echo $! > "$FAKE_HOME/pid"; echo started; wait"#;
        let (calls, mut told) = node_running(run(folder.path(), script));
        let host = updates(calls);
        let update = tokio::spawn(outlive(Arc::clone(&host), input()));
        started(&mut told).await;
        let pid = std::fs::read_to_string(folder.path().join("pid")).unwrap();
        assert!(running(pid.trim()));
        tokio::time::timeout(Duration::from_secs(10), host.close())
            .await
            .unwrap();
        let ran_on = running(pid.trim());
        if ran_on {
            // Only the sleep this test started.
            let _ = std::process::Command::new("/bin/kill")
                .arg(pid.trim())
                .status();
        }
        assert!(!ran_on, "the installer's child outlived ortresd");
        assert_eq!(finished(&mut told).await["error"], STOPPED);
        update.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn hands_nothing_back_while_a_program_runs() {
        let folder = tempfile::tempdir().unwrap();
        let script = r#"echo started; while [ ! -e "$FAKE_HOME/go" ]; do /bin/sleep 0.02; done"#;
        let start = run(folder.path(), script);
        let (calls, mut told) = node(move |tag, payload| {
            Some(match tag {
                START if payload["input"]["provider"] == "codex" => Exit::Success(start.clone()),
                START => Exit::Failure(Vec::new()),
                FINISH => Exit::Success(json!({ "providers": [] })),
                _ => Exit::Success(json!(true)),
            })
        });
        let host = updates(calls);
        let first = tokio::spawn(outlive(Arc::clone(&host), input()));
        started(&mut told).await;
        let second = host.update(json!({ "provider": "claude" })).await;
        std::fs::write(folder.path().join("go"), "").unwrap();
        assert_eq!(second, Err(update_error("claude", ALREADY_RUNNING)));
        first.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn sends_how_the_program_ended_again_after_the_connection_was_lost() {
        let folder = tempfile::tempdir().unwrap();
        let start = run(folder.path(), "exit 0");
        let (calls, mut told) =
            node(move |tag, _| (tag == START).then(|| Exit::Success(start.clone())));
        let update = tokio::spawn(outlive(quick(Arc::clone(&calls)), input()));
        let first = finished(&mut told).await;
        let again = reconnected(&calls, json!({ "providers": [1] }));
        let again = tokio::time::timeout(Duration::from_secs(10), again);
        assert_eq!(again.await.unwrap(), first);
        assert_eq!(update.await.unwrap(), Ok(json!({ "providers": [1] })));
    }

    #[tokio::test]
    async fn fails_an_update_node_lost_while_the_program_ran() {
        let folder = tempfile::tempdir().unwrap();
        let start = run(folder.path(), "exit 0");
        let (calls, _told) = node(move |tag, _| {
            Some(match tag {
                START => Exit::Success(start.clone()),
                _ => Exit::Failure(Vec::new()),
            })
        });
        assert_eq!(updates(calls).update(input()).await, Err(stopped()));
    }
}
