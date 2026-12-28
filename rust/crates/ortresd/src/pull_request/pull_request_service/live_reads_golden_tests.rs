//! The reads recorded by `rust/fixtures/golden/pullRequests/record-reads.mjs`, and what their
//! answers held here owe to Node.

use pretty_assertions::assert_eq;

use super::*;

/// In the order recorded: a later method is answered from what earlier ones left held.
const READS: [&str; 14] = [
    "activity",
    "changeBreakdown",
    "checks",
    "detail",
    "labelCandidates",
    "preview",
    "reviewerCandidates",
    "summary",
    "threadComments",
    "routing",
    "routingIdentity",
    "filterOptions",
    "list",
    "listStats",
];

/// Adds the project `p2` of `remote`, created after `p1`.
fn add_project(server: &Server, remote: &str) {
    let workspace = server._folder.path().join("api");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "--quiet"]);
    git(&workspace, &["remote", "add", "origin", remote]);
    rusqlite::Connection::open(server._folder.path().join("state.sqlite"))
        .unwrap()
        .execute(
            "INSERT INTO projection_projects (project_id, title, workspace_root, scripts_json,
               created_at, updated_at) VALUES ('p2', 'Api', ?1, '[]', ?2, ?2)",
            rusqlite::params![workspace.to_str().unwrap(), "2026-01-02T00:00:00.000Z"],
        )
        .unwrap();
}

async fn reading(replay: &Arc<Mutex<Replay>>, second: &str) -> Server {
    let server = server_over(
        "https://github.com/acme/web.git",
        None,
        replaying(Arc::clone(replay)),
        Asked::default(),
    )
    .await;
    add_project(&server, second);
    server
}

fn exchanges(method: &str) -> Vec<Value> {
    serde_json::from_str(&fixture(method, "host.json")).unwrap()
}

/// A GitHub that knows every recorded answer.
fn whole_recording() -> Arc<Mutex<Replay>> {
    Arc::new(Mutex::new(Replay {
        recorded: READS.iter().flat_map(|method| exchanges(method)).collect(),
        asked: Vec::new(),
    }))
}

/// How often the host was asked the GraphQL operation `name`.
fn asked_for(replay: &Arc<Mutex<Replay>>, name: &str) -> usize {
    lock(replay)
        .asked
        .iter()
        .filter(|asked| {
            asked["body"]["query"]
                .as_str()
                .is_some_and(|query| query.contains(&format!("query {name}(")))
        })
        .count()
}

/// Times of reading and what is counted from them differ between any two servers.
fn without_clock(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(without_clock),
        Value::Object(fields) => {
            for (key, value) in fields.iter_mut() {
                let is_time = value.is_i64() || value.is_u64();
                if (matches!(key.as_str(), "observedAt" | "version") && is_time)
                    || (key == "etag" && value.is_string())
                {
                    *value = json!("<CLOCK>");
                } else {
                    without_clock(value);
                }
            }
        }
        _ => {}
    }
}

fn plain(value: &Value, server: &Server) -> Value {
    let mut text = value.to_string();
    for folder in ["web", "api"] {
        let workspace = json!(server._folder.path().join(folder).to_str().unwrap()).to_string();
        text = text.replace(&workspace, &json!(format!("<ROOT>/{folder}")).to_string());
    }
    let mut value = serde_json::from_str(&text).unwrap();
    without_clock(&mut value);
    value
}

fn sorted(requests: impl Iterator<Item = Value>) -> Vec<String> {
    let mut requests: Vec<String> = requests
        // The fake answers at once, so of two reads side by side a failed one may end both.
        .filter(|request| {
            request["body"]["operationName"] != "ReviewThreads"
                || request["body"]["variables"]["number"] != 9
        })
        .map(|request| request.to_string())
        .collect();
    requests.sort();
    requests
}

#[tokio::test]
async fn the_reads_answer_like_node_in_the_recorded_cases() {
    let replay = Arc::new(Mutex::new(Replay::default()));
    let server = reading(&replay, "https://github.com/acme/api.git").await;
    let mut compared = 0;
    let mut wrong = Vec::new();
    for method in READS {
        let cases: Vec<Value> = serde_json::from_str(&fixture(method, "cases.json")).unwrap();
        let answers = fixture(method, "node.ndjson");
        assert_eq!(cases.len(), answers.lines().count(), "{method}");
        let recorded = exchanges(method);
        let requests = sorted(recorded.iter().map(|exchange| {
            let mut request = exchange.clone();
            request.as_object_mut().unwrap().remove("answer");
            request
        }));
        *lock(&replay) = Replay {
            recorded,
            asked: Vec::new(),
        };
        for (case, line) in cases.iter().zip(answers.lines()) {
            let name = case["name"].as_str().unwrap();
            let line: Value = serde_json::from_str(line).unwrap();
            assert_eq!(line["name"], case["name"]);
            let call = Arc::clone(&server.live)
                .call(case["method"].as_str().unwrap(), case["payload"].clone());
            let actual = match within(call).await {
                Ok(value) => json!({ "ok": value }),
                Err(Failure::Fail(error)) => json!({
                    "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] },
                }),
                // Node itself refuses an input ortresd cannot read.
                Err(other) if other == hand_back() => {
                    assert_eq!(line["exit"]["err"]["reasons"][0]["_tag"], "Die", "{name}");
                    compared += 1;
                    continue;
                }
                Err(other) => panic!("{method} {name}: {other:?}"),
            };
            let (actual, expected) = (plain(&actual, &server), plain(&line["exit"], &server));
            if actual != expected {
                wrong.push(format!(
                    "{method} {name}\n ortresd {actual}\n Node    {expected}"
                ));
            }
            compared += 1;
        }
        // Reads made side by side reach the host in either order.
        let asked = sorted(lock(&replay).asked.iter().cloned());
        if asked != requests {
            wrong.push(format!(
                "{method} asked\n ortresd {asked:#?}\n Node {requests:#?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    assert_eq!(compared, 59);
}

#[tokio::test]
async fn a_list_is_held_until_node_says_listings_are_old() {
    let replay = whole_recording();
    let server = reading(&replay, "https://github.com/acme/api.git").await;
    let list = || Arc::clone(&server.live).call("pullRequests.list", json!({ "state": "open" }));
    within(list()).await.unwrap();
    let first = asked_for(&replay, "PullRequestSearch");
    assert!(first > 0);
    within(list()).await.unwrap();
    assert_eq!(asked_for(&replay, "PullRequestSearch"), first);

    lock(&server.epochs)["listings"] = json!(1);
    within(list()).await.unwrap();
    // One less at most: which repositories search covers is remembered.
    assert!(asked_for(&replay, "PullRequestSearch") > first);
}

#[tokio::test]
async fn a_listed_pull_request_is_previewed_unasked_until_node_writes_to_it() {
    let replay = whole_recording();
    let server = reading(&replay, "https://github.com/acme/api.git").await;
    let list = Arc::clone(&server.live).call("pullRequests.list", json!({ "state": "open" }));
    within(list).await.unwrap();
    let twelve = json!({ "number": 12 });
    let preview = server.call("preview", twelve.clone()).await.unwrap();
    assert_eq!(preview["title"], "Change 12");
    assert_eq!(asked_for(&replay, "PullRequestPreview"), 0);

    lock(&server.epochs)["reads"] = json!(1);
    server.call("preview", twelve).await.unwrap();
    assert_eq!(asked_for(&replay, "PullRequestPreview"), 1);
}

#[tokio::test]
async fn node_hears_once_of_a_detail_read_here() {
    let replay = whole_recording();
    let server = reading(&replay, "https://github.com/acme/api.git").await;
    server.call("detail", json!({})).await.unwrap();
    server.call("detail", json!({})).await.unwrap();
    within(async {
        while lock(&server.told).is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let told: Vec<Value> = lock(&server.told)
        .iter()
        .map(|told| serde_json::from_str(told).unwrap())
        .collect();
    assert_eq!(told.len(), 1);
    assert_eq!(
        told[0]["reference"],
        json!({
            "projectId": "p1", "host": "github.com", "repository": "acme/web", "number": 7,
        })
    );
    assert_eq!(told[0]["summary"]["title"], "Speed up the list");
}

#[tokio::test]
async fn reads_over_another_hosts_project_go_back_to_node_unasked() {
    let replay = whole_recording();
    let server = reading(&replay, "https://gitlab.com/acme/api.git").await;
    let elsewhere = json!({ "projectId": "p2", "repository": "acme/api", "number": 2 });
    let here = json!({ "projectId": "p1", "repository": "acme/web", "number": 7 });
    for (method, payload) in [
        ("list", json!({ "state": "open" })),
        ("filterOptions", json!({ "kind": "labels" })),
        ("listStats", json!({ "refs": [here, elsewhere.clone()] })),
        ("routing", elsewhere),
        ("routingIdentity", json!({ "host": "gitlab.com" })),
    ] {
        let method = format!("pullRequests.{method}");
        let call = Arc::clone(&server.live).call(&method, payload);
        assert_eq!(within(call).await, Err(hand_back()), "{method}");
    }
    assert_eq!(lock(&replay).asked.len(), 0);

    let one = json!({ "state": "merged", "projectIds": ["p1"] });
    let answer = within(Arc::clone(&server.live).call("pullRequests.list", one)).await;
    assert_eq!(answer.unwrap()["entries"][0]["number"], 8);
}

#[tokio::test]
async fn without_node_no_read_asks_the_host() {
    let replay = whole_recording();
    let server = server_over(
        "https://github.com/acme/web.git",
        Some(Arc::new(NodeCalls::default())),
        replaying(Arc::clone(&replay)),
        Asked::default(),
    )
    .await;
    for method in READS {
        let cases: Vec<Value> = serde_json::from_str(&fixture(method, "cases.json")).unwrap();
        let name = format!("pullRequests.{method}");
        let call = Arc::clone(&server.live).call(&name, cases[0]["payload"].clone());
        assert_eq!(within(call).await, Err(hand_back()), "{method}");
    }
    assert_eq!(lock(&replay).asked.len(), 0);
}

#[tokio::test]
async fn an_agent_reads_and_reruns_a_check_of_github_here() {
    let replay = whole_recording();
    let job = "repos/acme/web/actions/jobs/5";
    let log = json!({ "status": 200, "body": "setup\nbuild\nError: boom\n" });
    lock(&replay).recorded.extend([
        json!({ "method": "GET", "path": format!("{job}/logs"), "answer": log }),
        json!({ "method": "GET", "path": job, "answer": {
            "status": 200, "body": json!({ "run_id": 1 }).to_string(),
        }}),
        json!({ "method": "POST", "path": format!("{job}/rerun"), "answer": {
            "status": 201, "body": "{}",
        }}),
    ]);
    let server = reading(&replay, "https://github.com/acme/api.git").await;
    let service = &server.live.rpc.pull_requests;
    let input = json!({
        "projectId": "p1", "repository": "acme/web", "number": 10,
        "check": "build", "tailLines": 2,
    });
    let logs = within(service.check_logs(&input)).await.unwrap();
    assert_eq!(
        json!(logs),
        json!([{
            "name": "build",
            "url": "https://github.com/acme/web/actions/runs/1/job/5",
            "log": "build\nError: boom",
            "truncated": true,
            "detail": null,
        }])
    );
    let reruns = within(service.rerun_checks(&input)).await.unwrap();
    assert_eq!(
        json!(reruns),
        json!([{ "name": "build", "rerun": true, "detail": null }])
    );
}
