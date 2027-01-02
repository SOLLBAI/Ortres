#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::node_calls::test_link::FakeLink as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use futures::StreamExt as _;
use ortres_protocol::{Exit, Session};
use pretty_assertions::assert_eq;

use super::*;
use crate::acp_registry_host::tests::test_process_host;
use crate::methods::is_local;

pub(crate) const FIXTURE: &str = "server.acpRegistryManagement";
pub(crate) const SCOPES: [&str; 3] = [
    "orchestration:read",
    "orchestration:operate",
    "providers:manage",
];

pub(crate) fn golden(name: &str) -> String {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden");
    std::fs::read_to_string(folder.join(name)).unwrap()
}

pub(crate) fn request(tag: &str, payload: &Value) -> Value {
    json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] })
}

/// `process.execPath`.
pub(crate) fn node_program() -> Option<String> {
    let output = std::process::Command::new("node")
        .args(["-p", "process.execPath"])
        .output();
    let path = String::from_utf8(output.ok()?.stdout).ok()?;
    Some(path.trim().to_owned()).filter(|path| !path.is_empty())
}

/// Node's side of OrtresdAcpManagement.ts over the agents of the recording.
struct Host {
    folder: tempfile::TempDir,
    calls: Arc<NodeCalls>,
    seen: Arc<Mutex<Vec<String>>>,
    db: Arc<Store>,
}

impl Host {
    fn new(node: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let database = folder.path().join("statev2.sqlite");
        let connection = Connection::open(&database).unwrap();
        connection
            .execute_batch(&golden("shell_snapshot/schema.sql"))
            .unwrap();
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS effect_sql_migrations (
                   migration_id INTEGER PRIMARY KEY, name TEXT);
                 INSERT INTO effect_sql_migrations (migration_id, name) VALUES (1000, 'last');",
            )
            .unwrap();
        std::fs::create_dir(folder.path().join("workspace")).unwrap();
        let host = Self {
            calls: Arc::new(NodeCalls::default()),
            seen: Arc::default(),
            db: Arc::new(Store::new(database, 1000)),
            folder,
        };
        host.add_rows("INTO projection_projects ");
        host.serve(node.to_owned());
        host
    }

    /// The recorded rows of the statements that hold `text`.
    fn add_rows(&self, text: &str) {
        let connection = Connection::open(self.folder.path().join("statev2.sqlite")).unwrap();
        let workspace = self.folder.path().join("workspace");
        let workspace = workspace.to_str().unwrap().replace('\'', "''");
        let rows = golden(&format!("{FIXTURE}/imported.sql"));
        let mut added = 0;
        for row in rows.lines().filter(|row| row.contains(text)) {
            connection
                .execute_batch(&row.replace("<workspace>", &workspace))
                .unwrap();
            added += 1;
        }
        assert_ne!(added, 0, "{text}");
    }

    fn serve(&self, node: String) {
        let agent = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/golden")
            .join(FIXTURE)
            .join("agent.cjs");
        let agents = self.folder.path().to_owned();
        let environment: HashMap<String, String> = std::env::vars().collect();
        let answer = move |tag: &str, payload: &Value| {
            let instance = payload["instanceId"].as_str().unwrap_or_default();
            match tag {
                INSTANCE => {
                    let refused = |reason: &str, message: &str| {
                        json!({ "refused": {
                            "_tag": "AcpRegistryOperationError",
                            "reason": reason,
                            "message": message,
                        } })
                    };
                    match instance {
                        "nobody" => refused(
                            "instance_not_found",
                            "Provider instance nobody was not found.",
                        ),
                        "codex" => refused(
                            "session_list_unsupported",
                            "Provider instance codex does not expose ACP session management.",
                        ),
                        _ => json!({
                            "driver": "acpRegistry",
                            "canList": instance != "bare",
                            "canDelete": instance != "bare",
                            "configurableProviders": instance != "bare",
                        }),
                    }
                }
                OPEN => {
                    let state = agents.join(format!("agent-{instance}"));
                    std::fs::create_dir_all(&state).unwrap();
                    json!({ "spawn": {
                        "command": node,
                        "args": [agent, instance, state],
                        "cwd": payload["cwd"],
                        "env": environment,
                        "shell": false,
                    } })
                }
                "acpManagementDeleteLeaseRenew" => json!(true),
                _ => Value::Null,
            }
        };
        let (weak, seen) = (Arc::downgrade(&self.calls), self.seen.clone());
        let mut requests = self.calls.subscribe();
        tokio::spawn(async move {
            while let Some(Ok(batch)) = requests.next().await {
                let Some(calls) = weak.upgrade() else { return };
                for request in batch {
                    let tag = request["tag"].as_str().unwrap();
                    let exit = Exit::Success(answer(tag, &request["payload"]));
                    seen.lock().unwrap().push(tag.to_owned());
                    calls.answer(request["id"].as_u64().unwrap(), exit);
                }
            }
        });
    }

    fn session(&self, scopes: &[&str]) -> Session {
        let scopes = Arc::new(scopes.iter().map(|&scope| scope.to_owned()).collect());
        let routes = routes_with(
            Router::new(),
            &scopes,
            &self.db,
            &self.calls,
            test_process_host,
        );
        Session::new(Arc::new(routes), Vec::new())
    }

    async fn exit(&self, tag: &str, payload: &Value) -> Value {
        let mut session = self.session(&SCOPES);
        session.handle_value(&request(tag, payload));
        let answer = tokio::time::timeout(Duration::from_secs(60), session.next()).await;
        answer.expect(tag).encode()["exit"].take()
    }

    /// What Node was asked since the last look, without the closes and renewals, which come at
    /// their own time.
    fn asked(&self) -> Vec<String> {
        let mut seen = std::mem::take(&mut *self.seen.lock().unwrap());
        seen.retain(|tag| tag != CLOSE && !tag.ends_with("Renew"));
        seen
    }

    /// The agent's methods since the last look, without `initialize`.
    fn agent_requests(&self, instance: &str) -> Vec<String> {
        let folder = self.folder.path().join(format!("agent-{instance}"));
        let log = folder.join("requests.ndjson");
        let requests = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::remove_file(log);
        requests
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["method"].clone())
            .map(|method| method.as_str().unwrap().to_owned())
            .filter(|method| method != "initialize")
            .collect()
    }
}

#[tokio::test]
async fn listing_sessions_issues_one_ownership_query() {
    use ortres_provider::provider_acp_registry::server_probe::management_timeout::AcpRegistrySession;
    use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};

    let connection = Connection::open_in_memory().unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    let sessions = (0..8)
        .map(|index| AcpRegistrySession {
            session_id: format!("session-{index}"),
            cwd: "/work".to_owned(),
            additional_directories: Vec::new(),
            title: None,
            updated_at: None,
            imported_thread_id: None,
        })
        .collect();
    let listed = AcpRegistryListSessionsResult {
        sessions,
        next_cursor: None,
        long_next_cursor: None,
        can_load: true,
        can_resume: true,
        can_delete: true,
    };
    let before = OWNERSHIP_QUERIES.load(std::sync::atomic::Ordering::SeqCst);
    let answer = with_imported_threads(&connection, "acpRegistry", "acp", listed).unwrap();
    assert_eq!(
        OWNERSHIP_QUERIES.load(std::sync::atomic::Ordering::SeqCst) - before,
        1
    );
    assert_eq!(answer["sessions"].as_array().unwrap().len(), 8);
}

#[tokio::test]
async fn answers_every_recorded_case_like_node() {
    let Some(node) = node_program() else {
        eprintln!("SKIPPED: this needs node");
        return;
    };
    let host = Host::new(&node);
    let (mut answers, mut recorded) = (Vec::new(), Vec::new());
    for line in golden(&format!("{FIXTURE}/node.ndjson")).lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let name = case["name"].as_str().unwrap();
        let (tag, payload) = (case["method"].as_str().unwrap(), &case["payload"]);
        if !handles(tag) {
            assert_eq!(tag, "server.importAcpRegistrySession");
            let instance = payload["instanceId"].as_str().unwrap();
            host.add_rows(&format!("provider-instance:{instance}:native-thread"));
            continue;
        }
        let answer = host.exit(tag, payload).await;
        answers.push(json!([name, answer]));
        recorded.push(json!([name, case["exit"]]));
    }
    assert_eq!(answers, recorded);
    assert_eq!(answers.len(), 40);
}

#[tokio::test]
async fn asks_node_and_the_agent_in_nodes_order() {
    let Some(node) = node_program() else {
        eprintln!("SKIPPED: this needs node");
        return;
    };
    let host = Host::new(&node);
    let target = json!({ "instanceId": "full", "projectId": "<project>" });
    let with = |extra: Value| {
        let mut payload = target.clone();
        let fields = extra.as_object().unwrap().clone();
        payload.as_object_mut().unwrap().extend(fields);
        payload
    };
    let provider =
        json!({ "providerId": "main", "apiType": "openai", "baseUrl": "https://a.example" });
    for (tag, extra, done, asked, agent) in [
        (
            SET_PROVIDER,
            provider,
            json!({ "configured": true }),
            vec![INSTANCE, OPEN, CLOSE_SESSIONS, OPEN, CONFIGURED],
            vec!["providers/list", "providers/set"],
        ),
        (
            DISABLE_PROVIDER,
            json!({ "providerId": "main" }),
            json!({ "disabled": true }),
            vec![INSTANCE, OPEN, CLOSE_SESSIONS, OPEN, CONFIGURED],
            vec!["providers/list", "providers/disable"],
        ),
        (
            DELETE_SESSION,
            json!({ "sessionId": "s2" }),
            json!({ "deleted": true }),
            vec![DELETE_TAGS.acquire, INSTANCE, OPEN, DELETE_TAGS.release],
            vec!["session/delete"],
        ),
    ] {
        let exit = host.exit(tag, &with(extra)).await;
        assert_eq!(exit, json!({ "_tag": "Success", "value": done }));
        assert_eq!(host.asked(), asked, "{tag}");
        assert_eq!(host.agent_requests("full"), agent, "{tag}");
    }

    // An unsupported provider stops no session and changes nothing.
    let unknown = with(json!({ "providerId": "none" }));
    host.exit(DISABLE_PROVIDER, &unknown).await;
    assert_eq!(host.asked(), [INSTANCE, OPEN]);
    assert_eq!(host.agent_requests("full"), ["providers/list"]);
}

fn valid_requests() -> [(&'static str, Value); 5] {
    let target = json!({ "instanceId": "full", "projectId": "<project>" });
    let with = |key: &str, value: &str| {
        let mut payload = target.clone();
        payload[key] = json!(value);
        payload
    };
    let mut set = with("providerId", "main");
    set["apiType"] = json!("openai");
    set["baseUrl"] = json!("");
    [
        (LIST_PROVIDERS, target.clone()),
        (SET_PROVIDER, set),
        (DISABLE_PROVIDER, with("providerId", "main")),
        (LIST_SESSIONS, target.clone()),
        (DELETE_SESSION, with("sessionId", "s1")),
    ]
}

#[tokio::test]
async fn says_that_the_agent_was_not_ready_where_nobody_answers() {
    let mut host = Host::new("node");
    host.calls = Arc::new(NodeCalls::default());
    for (tag, payload) in valid_requests() {
        let exit = host.exit(tag, &payload).await;
        let reason = if tag == DELETE_SESSION {
            "session_delete_failed"
        } else {
            "probe_failed"
        };
        assert_eq!(exit["cause"][0]["error"]["reason"], reason, "{tag}");
    }
}

#[tokio::test]
async fn each_method_asks_for_its_own_scope() {
    let host = Host::new("node");
    for (tag, payload) in valid_requests() {
        let scope = METHODS.iter().find(|(method, _)| *method == tag).unwrap().1;
        assert_eq!(crate::rpc_scopes::required_scope(tag), Some(scope), "{tag}");
        let others: Vec<&str> = SCOPES.into_iter().filter(|other| *other != scope).collect();
        let mut session = host.session(&others);
        session.handle_value(&request(tag, &payload));
        let error = session.next().await.encode()["exit"]["cause"][0]["error"].take();
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{tag}");
        assert_eq!(error["requiredPermission"], scope, "{tag}");
    }
    assert_eq!(host.asked(), Vec::<String>::new());
}

#[test]
fn takes_only_what_node_decodes_to_itself() {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    let taken = |tag: &str, payload: &Value| is_local(&request(tag, payload), &session);
    for (tag, valid) in valid_requests() {
        assert!(taken(tag, &valid), "{tag}");
        for (key, value) in [
            ("instanceId", json!(" full")),
            ("instanceId", json!("")),
            ("instanceId", json!(1)),
            ("projectId", json!("")),
            ("projectId", json!("p ")),
            ("projectId", json!(null)),
        ] {
            let mut payload = valid.clone();
            payload[key] = value;
            assert!(!taken(tag, &payload), "{tag} {payload}");
        }
        for payload in [json!(null), json!([]), json!({})] {
            assert!(!taken(tag, &payload), "{tag} {payload}");
        }
    }
    let [_, (_, set), (_, disable), (_, list), (_, delete)] = valid_requests();
    let changed = |valid: &Value, key: &str, value: Value| {
        let mut payload = valid.clone();
        payload[key] = value;
        payload
    };
    let headers = |headers: Value| changed(&set, "headers", headers);
    for payload in [
        headers(json!({})),
        headers(json!({ "x-key": " any " })),
        changed(&set, "apiType", json!("a".repeat(64))),
        changed(&set, "baseUrl", json!("a".repeat(2_048))),
    ] {
        assert!(taken(SET_PROVIDER, &payload), "{payload}");
    }
    for payload in [
        headers(json!(null)),
        headers(json!([])),
        headers(json!({ "": "v" })),
        headers(json!({ " x": "v" })),
        headers(json!({ "x": 1 })),
        headers(json!({ "x".repeat(129): "v" })),
        headers(json!({ "x": "v".repeat(8_193) })),
        changed(&set, "apiType", json!("a".repeat(65))),
        changed(&set, "baseUrl", json!("a".repeat(2_049))),
        changed(&set, "baseUrl", json!(null)),
        changed(&set, "providerId", json!("a".repeat(257))),
    ] {
        assert!(!taken(SET_PROVIDER, &payload), "{payload}");
    }
    let too_long = changed(&disable, "providerId", json!("a".repeat(257)));
    assert!(!taken(DISABLE_PROVIDER, &too_long));
    assert!(taken(LIST_SESSIONS, &changed(&list, "cursor", json!(""))));
    for cursor in [json!(null), json!(1), json!("a".repeat(65_537))] {
        assert!(!taken(LIST_SESSIONS, &changed(&list, "cursor", cursor)));
    }
    assert!(taken(
        LIST_SESSIONS,
        &changed(&list, "cursor", json!("a".repeat(4_000)))
    ));
    for id in [json!(" s"), json!(""), json!("a".repeat(1_025))] {
        assert!(!taken(DELETE_SESSION, &changed(&delete, "sessionId", id)));
    }
}

/// They need a live provider adapter, a controller or a pending sign-in, which only Node has.
#[test]
fn leaves_the_rest_of_the_family_to_node() {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    for (tag, payload) in [
        (
            "server.importAcpRegistrySession",
            json!({ "instanceId": "full", "projectId": "p", "sessionId": "s1" }),
        ),
        (
            "server.acceptAcpRegistryUrlAuth",
            json!({ "instanceId": "full", "elicitationId": "e" }),
        ),
    ] {
        assert!(!is_local(&request(tag, &payload), &session), "{tag}");
    }
}

#[tokio::test]
async fn an_agent_goes_on_to_a_sign_in_page_only_when_node_says_so() {
    for accepted in [true, false] {
        let calls = Arc::new(NodeCalls::default());
        let mut requests = calls.subscribe();
        let coordinator = make_coordinator();
        let relay = relay_sign_ins(
            coordinator.clone(),
            calls.clone(),
            "operation".to_owned(),
            "full".to_owned(),
        );
        let page = json!({ "elicitationId": "e", "url": "https://a.example/", "message": "m" });
        let answered = coordinator.request_url_authentication("full", page);
        let node = async {
            let asked = requests.next().await.unwrap().unwrap().remove(0);
            assert_eq!(asked["tag"], URL_AUTH);
            assert_eq!(asked["payload"]["operationId"], "operation");
            assert_eq!(asked["payload"]["action"]["url"], "https://a.example/");
            calls.answer(
                asked["id"].as_u64().unwrap(),
                Exit::Success(json!(accepted)),
            );
        };
        let both = async { tokio::join!(answered, node).0 };
        let answered = tokio::time::timeout(Duration::from_secs(10), both).await;
        assert_eq!(answered, Ok(accepted));
        relay.abort();
    }
}
