#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! The cases of apps/server/src/team/TeamWorkspaceService.test.ts and of the workflow lock in
//! teamLiveWork.test.ts, and what only ortresd has to hold.

use super::*;
use crate::node_calls::test_link::FakeLink as _;
use crate::owned_tables::testing::{HEAD, TestTables, tables, tables_expecting};
use futures::StreamExt;
use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

const AT: &str = "2026-01-01T00:00:00.000Z";

async fn call(tables: &TestTables, method: &str, payload: Value) -> Result<Value, Failure> {
    let input = WorkspaceWrite::read(method, &payload, Source::Client).expect("canonical payload");
    write(&tables.owned, &Arc::default(), Caller::Client, input).await
}

async fn ok(tables: &TestTables, method: &str, payload: Value) -> Value {
    call(tables, method, payload).await.expect(method)
}

async fn save(tables: &TestTables, project: &str, state: &Value) -> Value {
    let payload = json!({ "projectId": project, "state": state.to_string() });
    ok(tables, "save", payload).await
}

fn get(tables: &TestTables, payload: Value) -> Value {
    tables
        .store()
        .read(|connection| crate::team_workspace::answer(connection, &payload))
        .expect("answered")
}

fn state(tables: &TestTables, project: &str) -> Value {
    let read = get(tables, json!({ "projectId": project }));
    serde_json::from_str(read["state"].as_str().expect("state")).expect("json")
}

fn messages(range: std::ops::RangeInclusive<usize>) -> Vec<Value> {
    range
        .map(|index| json!({ "id": format!("m{index}"), "text": "x", "at": AT }))
        .collect()
}

#[tokio::test]
async fn stores_one_document_per_project_in_place() {
    let tables = tables();
    assert_eq!(
        get(&tables, json!({ "projectId": "p" })),
        json!({ "state": null, "updatedAt": null, "revision": null })
    );
    let first = save(&tables, "p", &json!({ "agents": [], "edges": [] })).await;
    assert_eq!(first["revision"], first["updatedAt"]);
    assert_eq!(
        get(&tables, json!({ "projectId": "p" })),
        json!({
            "state": r#"{"agents":[],"edges":[]}"#,
            "updatedAt": first["revision"], "revision": first["revision"],
        })
    );
    save(&tables, "p", &json!({ "agents": [{ "id": "a" }] })).await;
    assert_eq!(state(&tables, "p"), json!({ "agents": [{ "id": "a" }] }));
}

#[tokio::test]
async fn a_saved_tail_keeps_the_history_it_never_loaded() {
    let tables = tables();
    let full = json!({ "version": 1, "messages": { "agent-1": messages(1..=100) } });
    save(&tables, "p", &full).await;
    let bounded = get(
        &tables,
        json!({ "projectId": "p", "messagesPerConversation": 40 }),
    );
    assert_eq!(bounded["olderMessages"], json!(["agent-1"]));
    let tail: Value =
        serde_json::from_str(bounded["state"].as_str().expect("state")).expect("json");
    assert_eq!(tail["messages"]["agent-1"][0]["id"], "m61");
    save(&tables, "p", &tail).await;
    assert_eq!(state(&tables, "p"), full);
}

#[tokio::test]
async fn retains_only_recent_history() {
    let tables = tables();
    let doc = json!({
        "messages": { "agent-1": messages(1..=2_105) },
        "tasks": messages(1..=1_105), "groupRequests": messages(1..=605),
        "events": messages(1..=255),
    });
    save(&tables, "p", &doc).await;
    assert_eq!(
        state(&tables, "p"),
        json!({
            "messages": { "agent-1": messages(106..=2_105) },
            "tasks": messages(106..=1_105), "groupRequests": messages(106..=605),
            "events": messages(56..=255),
        })
    );
}

#[tokio::test]
async fn rejects_a_stale_save_and_takes_the_reread_one() {
    let tables = tables();
    let initial = save(&tables, "p", &json!({ "tasks": [] })).await;
    let with = |revision: &Value, ids: &[&str]| {
        let tasks: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
        json!({
            "projectId": "p", "revision": revision,
            "state": json!({ "tasks": tasks }).to_string(),
        })
    };
    let saved = ok(&tables, "save", with(&initial["revision"], &["a"])).await;
    assert!(saved["revision"].as_str() > initial["revision"].as_str());
    assert_eq!(
        call(&tables, "save", with(&initial["revision"], &["b"])).await,
        Err(Failure::Fail(json!({
            "_tag": "TeamWorkspaceError",
            "message": "The team workspace changed since this revision was read; refetch and retry. (revision)",
            "projectId": "p",
        })))
    );
    ok(&tables, "save", with(&saved["revision"], &["a", "b"])).await;
    assert_eq!(
        state(&tables, "p"),
        json!({ "tasks": [{ "id": "a" }, { "id": "b" }] })
    );
    // A revision for a document that does not exist is stale too.
    let mut first = with(&initial["revision"], &[]);
    first["projectId"] = json!("empty");
    assert!(call(&tables, "save", first).await.is_err());
}

#[test]
fn a_revision_always_moves_forward() {
    let next = |previous, now| next_revision(previous, now);
    assert_eq!(next(None, AT), AT);
    assert_eq!(next(Some("not a date"), AT), AT);
    assert_eq!(next(Some(AT), AT), "2026-01-01T00:00:00.001Z");
    assert_eq!(
        next(Some("2027-01-01T00:00:00.000Z"), AT),
        "2027-01-01T00:00:00.001Z"
    );
    assert_eq!(next(Some("2025-01-01T00:00:00.000Z"), AT), AT);
}

#[tokio::test]
async fn one_client_holds_a_requests_lease() {
    let tables = tables();
    let request = |client: &str| json!({ "projectId": "p", "requestId": "r", "clientId": client });
    let held = |client: &str, claimed: bool| json!({ "claimed": claimed, "ownerId": client });
    assert_eq!(
        ok(&tables, "claimRequest", request("tab-a")).await,
        held("tab-a", true)
    );
    assert_eq!(
        ok(&tables, "claimRequest", request("tab-b")).await,
        held("tab-a", false)
    );
    assert_eq!(
        ok(&tables, "claimRequest", request("tab-a")).await,
        held("tab-a", true)
    );
    assert_eq!(
        ok(&tables, "releaseRequest", request("tab-b")).await,
        json!({ "released": false })
    );
    let mut settle = request("tab-a");
    settle["settled"] = json!(true);
    assert_eq!(
        ok(&tables, "releaseRequest", settle).await,
        json!({ "released": true })
    );
    // The one final answer is recorded: nobody may claim and answer again.
    for client in ["tab-a", "tab-b"] {
        assert_eq!(
            ok(&tables, "claimRequest", request(client)).await,
            held("tab-a", false)
        );
    }
    let mut other = request("tab-a");
    other["requestId"] = json!("r2");
    ok(&tables, "claimRequest", other.clone()).await;
    ok(&tables, "releaseRequest", other.clone()).await;
    other["clientId"] = json!("tab-b");
    assert_eq!(
        ok(&tables, "claimRequest", other).await,
        held("tab-b", true)
    );
}

#[test]
fn an_expired_lease_can_be_taken_over() {
    let tables = tables();
    let node = tables.node();
    let claim = |client: &str, now: i64| {
        let input = ClaimRequest {
            project_id: "p".into(),
            request_id: "r".into(),
            client_id: client.into(),
            ttl_ms: 1,
        };
        claim_request(&node, &input, now).expect("claim")["claimed"].clone()
    };
    assert_eq!(claim("tab-a", 1_000), true);
    assert_eq!(claim("tab-b", 1_000), false);
    assert_eq!(claim("tab-b", 1_001), true);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_one_of_two_racing_clients_gets_the_lease() {
    let tables = tables();
    for round in 0..20 {
        let other = Arc::new(OwnedTables::default());
        other.set_location(tables.path.clone(), HEAD);
        let claim = |owned: Arc<OwnedTables>, client: &str| {
            let request = format!("r{round}");
            let payload = json!({ "projectId": "p", "requestId": request, "clientId": client });
            let input =
                WorkspaceWrite::read("claimRequest", &payload, Source::Client).expect("claim");
            tokio::spawn(async move { write(&owned, &Arc::default(), Caller::Client, input).await })
        };
        let (a, b) = (claim(tables.owned.clone(), "a"), claim(other, "b"));
        let results = [
            a.await.expect("joined").expect("claim"),
            b.await.expect("joined").expect("claim"),
        ];
        assert_eq!(results.iter().filter(|r| r["claimed"] == true).count(), 1);
        assert_eq!(results[0]["ownerId"], results[1]["ownerId"]);
    }
}

fn team(x: i64, status: &str) -> Value {
    json!({
        "agents": [{ "id": "w", "groupId": "team-1", "x": x, "y": 0, "status": status }],
        "edges": [], "groups": [{ "id": "team-1", "name": "Team" }], "tasks": [],
    })
}

/// Saves with a Node that answers each workflow check with the next of `answers`, running
/// `during` before it answers. Returns the save's result and how often Node was asked.
async fn save_checked(
    tables: &TestTables,
    state: &Value,
    answers: Vec<Exit>,
    during: impl Fn(&Value) + Send + 'static,
) -> (Result<Value, Failure>, usize) {
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let answering = tokio::spawn({
        let (node, asked) = (node.clone(), asked.clone());
        async move {
            for answer in answers {
                let request = requests.next().await.expect("asked").expect("request");
                asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                assert_eq!(request[0]["tag"], WORKFLOW_WRITE_REFUSAL);
                during(&request[0]["payload"]);
                node.answer(request[0]["id"].as_u64().expect("id"), answer);
            }
            // Keeps the subscription open until the save is done.
            requests.next().await
        }
    });
    let payload = json!({ "projectId": "p", "state": state.to_string() });
    let input = WorkspaceWrite::read("save", &payload, Source::Client).expect("save");
    let result = write(&tables.owned, &node, Caller::Client, input).await;
    answering.abort();
    (result, asked.load(std::sync::atomic::Ordering::SeqCst))
}

#[tokio::test]
async fn a_locked_workflow_refuses_its_edit_only() {
    let tables = tables();
    save(&tables, "p", &team(0, "idle")).await;
    let locked = Exit::Success(json!("Worker is working"));
    let expected = (team(0, "idle").to_string(), team(300, "idle").to_string());
    let (refused, asked) =
        save_checked(&tables, &team(300, "idle"), vec![locked], move |payload| {
            assert_eq!(payload["stored"], expected.0);
            assert_eq!(payload["next"], expected.1);
        })
        .await;
    assert_eq!(asked, 1);
    assert_eq!(
        refused,
        Err(Failure::Fail(json!({
            "_tag": "TeamWorkspaceError",
            "message": "Worker is working",
            "projectId": "p",
            "reason": "workflowLocked",
        })))
    );
    assert_eq!(state(&tables, "p"), team(0, "idle"));
    // A status update carries no workflow diff, so it needs no answer from Node.
    let (saved, asked) = save_checked(&tables, &team(0, "running"), vec![], |_| ()).await;
    assert!(saved.is_ok());
    assert_eq!(asked, 0);
    assert_eq!(state(&tables, "p"), team(0, "running"));
}

#[tokio::test]
async fn a_document_changed_during_the_check_is_judged_again() {
    let tables = tables();
    save(&tables, "p", &team(0, "idle")).await;
    let allowed = || Exit::Success(Value::Null);
    let (path, first) = (tables.path.clone(), std::sync::Once::new());
    let (saved, asked) = save_checked(
        &tables,
        &team(300, "idle"),
        vec![allowed(), allowed()],
        move |_| {
            first.call_once(|| {
                let other = Connection::open(&path).expect("open");
                other
                    .execute(
                        "UPDATE agent_team_workspaces SET state_json = ?1",
                        [team(1, "running").to_string()],
                    )
                    .expect("another save");
            });
        },
    )
    .await;
    assert!(saved.is_ok());
    assert_eq!(asked, 2);
    assert_eq!(state(&tables, "p"), team(300, "idle"));
}

#[tokio::test]
async fn an_edit_node_cannot_judge_is_not_saved() {
    let tables = tables();
    save(&tables, "p", &team(0, "idle")).await;
    let edit = json!({ "projectId": "p", "state": team(300, "idle").to_string() });
    let refused = |result: Result<Value, Failure>| match result {
        Err(Failure::Fail(error)) => {
            assert_eq!(error["message"], NOT_SAVED);
            assert_eq!(error.get("reason"), None);
        }
        other => panic!("expected a failure, got {other:?}"),
    };
    refused(call(&tables, "save", edit.clone()).await);
    let died = vec![Exit::die("no")];
    refused(
        save_checked(&tables, &team(300, "idle"), died, |_| ())
            .await
            .0,
    );
    assert_eq!(state(&tables, "p"), team(0, "idle"));
    // Node's own tools save without the check, as they judge their edits themselves.
    let mut own = edit;
    own["checkWorkflow"] = json!(false);
    let as_client = call(&tables, "save", own.clone()).await;
    assert!(as_client.is_err());
    let own = WorkspaceWrite::read("save", &own, Source::Node).expect("save");
    write(&tables.owned, &Arc::default(), Caller::Node, own)
        .await
        .expect("saved");
    assert_eq!(state(&tables, "p"), team(300, "idle"));
}

#[tokio::test]
async fn a_stale_revision_is_refused_before_the_workflow_check() {
    let tables = tables();
    save(&tables, "p", &team(0, "idle")).await;
    let stale = json!({
        "projectId": "p", "revision": "1999-01-01T00:00:00.000Z",
        "state": team(300, "idle").to_string(),
    });
    match call(&tables, "save", stale).await {
        Err(Failure::Fail(error)) => {
            assert!(
                error["message"]
                    .as_str()
                    .expect("message")
                    .contains("revision")
            );
        }
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test]
async fn moves_a_team_between_projects_or_says_why_not() {
    let tables = tables();
    let mut from = team(5, "idle");
    from["messages"] = json!({ "team-1": [{ "id": "1" }], "other": [] });
    let text = from.to_string().replace("\"Team\"", r#""cut \ud83d""#);
    let payload = json!({ "projectId": "a", "state": text });
    ok(&tables, "save", payload).await;
    let to = |from: &str, to: &str, group: &str| json!({ "fromProjectId": from, "toProjectId": to, "groupId": group });
    let missing = json!({ "moved": false, "reason": "missing-team" });
    assert_eq!(ok(&tables, "moveTeam", to("a", "b", "nope")).await, missing);
    assert_eq!(
        ok(&tables, "moveTeam", to("none", "b", "team-1")).await,
        missing
    );
    assert_eq!(
        ok(&tables, "moveTeam", to("a", "a", "nope")).await,
        json!({ "moved": true })
    );
    ok(
        &tables,
        "save",
        json!({ "projectId": "broken", "state": "not json" }),
    )
    .await;
    assert_eq!(
        call(&tables, "moveTeam", to("a", "broken", "team-1")).await,
        Err(Failure::Fail(json!({
            "_tag": "TeamWorkspaceError",
            "message": "The target project's team workspace could not be read.",
            "projectId": "broken",
        })))
    );
    assert_eq!(
        ok(&tables, "moveTeam", to("a", "b", "team-1")).await,
        json!({ "moved": true })
    );
    let left = state(&tables, "a");
    assert_eq!(left["groups"], json!([]));
    assert_eq!(left["messages"], json!({ "other": [] }));
    let moved: String = tables
        .node()
        .query_row(
            "SELECT state_json FROM agent_team_workspaces WHERE project_id = 'b'",
            [],
            |row| row.get(0),
        )
        .expect("moved");
    assert!(moved.contains(r#""name":"cut \ud83d""#));
    assert!(moved.contains(r#""team-1":[{"id":"1"}]"#));
}

#[tokio::test]
async fn a_team_with_a_running_request_stays() {
    let tables = tables();
    let mut from = team(0, "idle");
    from["groupRequests"] = json!([{ "id": "r", "groupId": "team-1", "status": "running" }]);
    save(&tables, "a", &from).await;
    let to = json!({ "fromProjectId": "a", "toProjectId": "b", "groupId": "team-1" });
    assert_eq!(
        ok(&tables, "moveTeam", to).await,
        json!({ "moved": false, "reason": "team-running" })
    );
    assert_eq!(state(&tables, "a"), from);
}

#[tokio::test]
async fn a_newer_databases_workspaces_are_nodes() {
    let tables = tables_expecting(HEAD - 1);
    let payload = json!({ "projectId": "p", "state": "{}" });
    let deferred = crate::methods::hand_back_because(crate::methods::HandBack::Db);
    assert_eq!(call(&tables, "save", payload).await, Err(deferred));
}

#[test]
fn answers_canonical_payloads_only() {
    let request = json!({ "projectId": "p", "requestId": "", "clientId": "" });
    assert!(WorkspaceWrite::read("claimRequest", &request, Source::Client).is_some());
    for (method, key, bad) in [
        ("save", "projectId", json!(" p")),
        ("save", "revision", json!(null)),
        ("save", "state", json!("x".repeat(STATE_MAX_LENGTH + 1))),
        ("claimRequest", "ttlMs", json!(0)),
        ("claimRequest", "clientId", json!("x".repeat(201))),
        ("releaseRequest", "settled", json!(null)),
        ("moveTeam", "groupId", json!(1)),
    ] {
        let mut payload = json!({
            "projectId": "p", "state": "{}", "requestId": "r", "clientId": "c",
            "fromProjectId": "a", "toProjectId": "b", "groupId": "g",
        });
        assert!(
            WorkspaceWrite::read(method, &payload, Source::Client).is_some(),
            "{method}"
        );
        payload[key] = bad;
        assert!(
            WorkspaceWrite::read(method, &payload, Source::Client).is_none(),
            "{method} {key}"
        );
    }
}

/// Which workflows are locked is Node's to say, so its answer here is the recorded one.
#[tokio::test]
async fn answers_as_node_does_in_the_recorded_cases() {
    const LOCKED: &str = "The team is running (Worker is working). The workflow can't be changed until they finish. Try again after the run.";
    let tables = &tables();
    let node = &Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let answering = tokio::spawn({
        let node = node.clone();
        async move {
            while let Some(Ok(request)) = requests.next().await {
                let id = request[0]["id"].as_u64().expect("id");
                node.answer(id, Exit::Success(json!(LOCKED)));
            }
        }
    });
    crate::owned_tables::testing::replay(
        include_str!("../../../../fixtures/golden/teamWorkspace/cases.json"),
        include_str!("../../../../fixtures/golden/teamWorkspace/node.ndjson"),
        |method, payload| async move {
            match method
                .strip_prefix("teamWorkspace.")
                .expect("a workspace method")
            {
                "get" => Ok(get(tables, payload)),
                method => {
                    let input = WorkspaceWrite::read(method, &payload, Source::Client)
                        .expect("canonical payload");
                    write(&tables.owned, node, Caller::Client, input).await
                }
            }
        },
    )
    .await;
    answering.abort();
}
