//! Repeats what the real services of Node answered (`rust/fixtures/golden/forge_without_node`).

use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use futures::StreamExt as _;
use pretty_assertions::assert_eq;

use super::app_sign_in::SettingsHere;
use super::*;
use crate::forge::source_control_github::server_git_hub_app_sign_in::{
    Dependencies, FormRequest, GitHubAppSignIn,
};
use crate::node_calls::NodeCalls;
use crate::owned_tables::now_millis;

fn golden() -> &'static Value {
    static GOLDEN: OnceLock<Value> = OnceLock::new();
    GOLDEN.get_or_init(|| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/golden/forge_without_node/node.json");
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    })
}

fn steps(case: &Value) -> impl Iterator<Item = (&Value, &Value)> {
    let steps = case["steps"].as_array().unwrap();
    steps.iter().zip(case["results"].as_array().unwrap())
}

fn heard_now(events: &mut feeds::Events) -> Vec<Value> {
    let mut heard = Vec::new();
    while let Some(Some(event)) = events.next().now_or_never() {
        heard.push(event);
    }
    heard
}

/// What tells of pull requests here, and the revisions it raised.
fn pull_requests() -> (Arc<PullRequests>, Arc<Mutex<Vec<i64>>>) {
    let revisions = Arc::new(Mutex::new(Vec::new()));
    let raised = Arc::clone(&revisions);
    let pull_requests = PullRequests::new(
        source_control_definitions().unwrap(),
        // Every reference of the recording is spelled as its project spells it.
        Arc::new(|reference| std::future::ready(Some(reference)).boxed()),
        Arc::new(move |revision| raised.lock().unwrap().push(revision)),
    );
    (pull_requests, revisions)
}

#[tokio::test]
async fn keeps_epochs_and_tells_of_changes_as_node_does() {
    for case in golden()["pullRequests"].as_array().unwrap() {
        let (pull_requests, revisions) = pull_requests();
        let mut merges = pull_requests.feed("merges").unwrap();
        let mut states = pull_requests.feed("pullRequestStates").unwrap();
        for (index, (step, expected)) in steps(case).enumerate() {
            let place = format!("{}, step {index}", case["name"]);
            let answer = pull_requests.answer(step["ask"].as_str().unwrap(), &step["payload"]);
            let mut answer = answer.unwrap().await.unwrap();
            if let Some(instance) = answer.get_mut("instance") {
                assert!(instance.as_i64().is_some_and(|instance| instance > 0));
                *instance = json!(0);
            }
            assert_eq!(answer, expected["answer"], "{place}");
            let told = [
                (
                    "revisions",
                    json!(std::mem::take(&mut *revisions.lock().unwrap())),
                ),
                ("merges", json!(heard_now(&mut merges))),
                ("states", json!(heard_now(&mut states))),
            ];
            for (kind, told) in told {
                let expected = expected.get(kind).cloned();
                assert_eq!(
                    told,
                    expected.unwrap_or_else(|| json!([])),
                    "{place}: {kind}"
                );
            }
        }
    }
}

#[tokio::test]
async fn the_changes_of_a_pull_request_that_nothing_reads_end_at_once() {
    let (pull_requests, _) = pull_requests();
    let node = Arc::<NodeCalls>::default();
    node.answer_here(answers_of(pull_requests, AppSignIn::new(Box::new(|| None))));
    let feed = json!({ "topic": "pullRequestChanges", "reference": {} });
    let mut changes = crate::orchestrator_host_ports::host_events::follow(&node, feed);
    let ended = tokio::time::timeout(Duration::from_secs(20), changes.next()).await;
    assert_eq!(ended, Ok(None));
}

#[tokio::test]
async fn a_reference_that_no_project_serves_forgets_nothing() {
    let pull_requests = PullRequests::new(
        source_control_definitions().unwrap(),
        Arc::new(|_| std::future::ready(None).boxed()),
        Arc::new(|_| {}),
    );
    let reference = json!({
        "projectId": "gone", "host": "github.com", "repository": "acme/shop", "number": 1,
    });
    let forget = json!({ "reference": reference });
    let forgotten = pull_requests.answer("orchestrationPullRequestForget", &forget);
    assert_eq!(forgotten.unwrap().await, Ok(Value::Null));
    let epochs = pull_requests.answer("pullRequestEpochs", &reference);
    let epochs = epochs.unwrap().await.unwrap();
    assert_eq!(
        (&epochs["reads"], &epochs["everything"]),
        (&json!(0), &json!(0))
    );
}

/// The sign-in, the settings that it changes and the requests that it sent.
type App = (Arc<AppSignIn>, Arc<Mutex<Value>>, Arc<Mutex<Vec<Value>>>);

fn app(case: &Value) -> App {
    let sign_ins = match &case["session"] {
        Value::Null => json!({}),
        session => json!({ "github.com": session }),
    };
    let settings = json!({ "sourceControlHosts": { "github": { "signIns": sign_ins } } });
    let settings = Arc::new(Mutex::new(settings));
    let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
    let (saved, sent, reply) = (
        Arc::clone(&settings),
        Arc::clone(&requests),
        case["reply"].clone(),
    );
    let sign_in = AppSignIn::new(Box::new(move || {
        let (read, written) = (Arc::clone(&saved), Arc::clone(&saved));
        let (sent, reply) = (Arc::clone(&sent), reply.clone());
        Some(GitHubAppSignIn::make(Dependencies {
            settings: Arc::new(SettingsHere {
                read: Arc::new(move || {
                    let settings = read.lock().unwrap().clone();
                    std::future::ready(Some(Arc::new(settings))).boxed()
                }),
                update: Arc::new(move |patch| {
                    // The only patch replaces the sign-ins.
                    *written.lock().unwrap() = patch;
                    std::future::ready(Ok(())).boxed()
                }),
            }),
            http_client: Arc::new(move |request: FormRequest| {
                let form: HashMap<&str, String> = request.form.into_iter().collect();
                let request = json!({ "url": request.url, "form": form });
                sent.lock().unwrap().push(request);
                let status = u16::try_from(reply["status"].as_u64().unwrap()).unwrap();
                let body = reply["body"].to_string().into_bytes();
                std::future::ready(Ok((status, body))).boxed()
            }),
            client_id: Some("Iv-made-up".to_owned()),
            now: Arc::new(|| now_millis() as f64),
            sleep: Arc::new(|_| std::future::pending().boxed()),
        }))
    }));
    (sign_in, settings, requests)
}

#[tokio::test]
async fn refreshes_and_saves_the_app_sign_in_as_node_does() {
    for case in golden()["app"].as_array().unwrap() {
        let (sign_in, settings, requests) = app(case);
        for (index, (step, expected)) in steps(case).enumerate() {
            let place = format!("{}, step {index}", case["name"]);
            let answer = sign_in.answer(step["ask"].as_str().unwrap(), &step["payload"]);
            match answer.unwrap().await {
                Ok(answer) => assert_eq!(Some(&answer), expected.get("answer"), "{place}"),
                Err(error) => assert_eq!(json!(error), expected["died"], "{place}"),
            }
            let saved =
                settings.lock().unwrap()["sourceControlHosts"]["github"]["signIns"]["github.com"]
                    .as_str()
                    .map(|session| {
                        let session: Value = serde_json::from_str(session).unwrap();
                        json!([session["accessToken"], session["refreshToken"]])
                    });
            assert_eq!(json!(saved), expected["saved"], "{place}");
            let sent = std::mem::take(&mut *requests.lock().unwrap());
            let expected_requests = expected["requests"].as_array().cloned();
            assert_eq!(sent, expected_requests.unwrap_or_default(), "{place}");
        }
    }
}

#[tokio::test]
async fn answers_as_node_would_and_leaves_the_rest() {
    let (pull_requests, _) = pull_requests();
    let node = NodeCalls::default();
    node.answer_here(answers_of(pull_requests, AppSignIn::new(Box::new(|| None))));
    let ask = |tag, payload| node.call(tag, payload, Duration::from_secs(30));
    for tag in ["sourceControlRescanned", "refreshWorkspaceEntries"] {
        assert_eq!(
            ask(tag, json!({ "cwd": "/made/up" })).await,
            Ok(Value::Null)
        );
    }
    let read = json!({ "read": "detail", "reference": {} });
    let read = ask("orchestrationPullRequestRead", read).await.unwrap();
    assert_eq!(read["error"]["_tag"], "PullRequestOperationError");
    assert_eq!(read["error"]["operation"], "detail");
    assert!(
        ask("githubAppToken", json!({ "host": "github.com" }))
            .await
            .is_err()
    );
    assert!(ask("anotherTag", json!({})).await.is_err());
}
