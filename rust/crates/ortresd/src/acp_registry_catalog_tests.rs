#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::*;
use crate::node_calls::test_link::FakeLink as _;
use crate::vcs_write::HELD_FOR;
use futures::FutureExt as _;
use ortres_protocol::Exit;
use pretty_assertions::assert_eq;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

const MINUTE: u64 = 60_000;

fn binary() -> Value {
    json!({ "binary": { "linux-x86_64": {
        "archive": "https://example.test/agent.tar.gz", "cmd": "example-agent"
    } } })
}

fn npx(package: &str) -> Value {
    json!({ "npx": { "package": package } })
}

fn agent(id: &str, name: &str, distribution: Value) -> Value {
    json!({
        "id": id, "name": name, "version": "1.2.3", "description": "Example ACP agent",
        "distribution": distribution
    })
}

fn registry(agents: &[Value]) -> Vec<u8> {
    json!({ "version": "1.0.0", "agents": agents })
        .to_string()
        .into_bytes()
}

struct Fixture {
    base: tempfile::TempDir,
    catalog: Arc<AcpRegistryCatalog>,
    requests: Arc<AtomicUsize>,
    response: Arc<Mutex<Option<Vec<u8>>>>,
}

fn fixture(response: Option<Vec<u8>>) -> Fixture {
    let base = tempfile::tempdir().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let response = Arc::new(Mutex::new(response));
    let (count, body) = (requests.clone(), response.clone());
    let catalog = AcpRegistryCatalog::with_fetch(
        &base.path().join("userdata"),
        Box::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            let body = body.lock().unwrap().clone();
            Box::pin(async move {
                tokio::task::yield_now().await;
                body
            })
        }),
    );
    Fixture {
        base,
        catalog: Arc::new(catalog),
        requests,
        response,
    }
}

/// Stands in for Node: `answer` gets each call's tag and payload; `None` fails the call.
pub(super) struct FakeNode {
    pub(super) calls: Arc<NodeCalls>,
    pub(super) seen: Arc<Mutex<Vec<(String, Value)>>>,
}

pub(super) fn fake_node(
    answer: impl Fn(&str, &Value) -> Option<Value> + Send + 'static,
) -> FakeNode {
    let calls = Arc::new(NodeCalls::default());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut requests = calls.subscribe();
    let (node, log) = (Arc::downgrade(&calls), seen.clone());
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            let Some(node) = node.upgrade() else { return };
            for request in batch {
                let tag = request["tag"].as_str().unwrap().to_owned();
                let answer = answer(&tag, &request["payload"]);
                log.lock().unwrap().push((tag, request["payload"].clone()));
                let exit = answer.map_or_else(|| Exit::die("refused"), Exit::Success);
                node.answer(request["id"].as_u64().unwrap(), exit);
            }
        }
    });
    FakeNode { calls, seen }
}

impl FakeNode {
    pub(super) fn tags(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        seen.iter().map(|(tag, _)| tag.clone()).collect()
    }
}

fn search_node(managers: &'static [&'static str]) -> FakeNode {
    fake_node(move |tag, _| {
        (tag == SEARCH_HOST).then(
            || json!({ "platform": "linux", "architecture": "x64", "packageManagers": managers }),
        )
    })
}

fn leasing_node() -> FakeNode {
    fake_node(|tag, _| {
        Some(if tag == UNINSTALL_LEASE_RENEW {
            json!(true)
        } else {
            Value::Null
        })
    })
}

fn ids(result: &Value) -> Vec<&str> {
    let agents = result["agents"].as_array().unwrap();
    agents.iter().map(|a| a["id"].as_str().unwrap()).collect()
}

#[test]
fn takes_only_search_inputs_node_would_keep() {
    for payload in [
        json!({ "query": "" }),
        json!({ "query": " codex ", "extra": 1 }),
        json!({ "query": "x".repeat(120), "limit": 1 }),
        json!({ "query": "x", "limit": 512 }),
    ] {
        assert!(is_valid_search(&payload), "{payload}");
    }
    for payload in [
        json!(null),
        json!({}),
        json!({ "query": 1 }),
        json!({ "query": "x".repeat(121) }),
        json!({ "query": "\u{feff}x" }),
        json!({ "query": "x", "limit": null }),
        json!({ "query": "x", "limit": 0 }),
        json!({ "query": "x", "limit": 513 }),
        json!({ "query": "x", "limit": 1.5 }),
    ] {
        assert!(!is_valid_search(&payload), "{payload}");
    }
}

#[test]
fn takes_only_agent_ids_that_are_safe_folder_names() {
    assert!(is_valid_uninstall(&json!({ "agentId": "codex-acp" })));
    for id in [
        json!("../x"),
        json!(".."),
        json!(""),
        json!(" codex"),
        json!("Codex"),
        json!("a/b"),
        json!("a".repeat(129)),
        json!(1),
        json!(null),
    ] {
        assert!(!is_valid_uninstall(&json!({ "agentId": id })), "{id}");
    }
}

#[tokio::test]
async fn searches_compatible_agents_with_deterministic_ranking_and_bounded_metadata() {
    let mut exact = agent("codex-acp", "Codex", npx("@example/acp@1.2.3"));
    exact["authors"] = json!(["OpenAI", "Zed Industries"]);
    exact["license"] = json!("Apache-2.0");
    exact["website"] = json!("https://example.test/codex");
    exact["repository"] = json!("https://example.test/codex/source");
    exact["icon"] = json!("https://example.test/codex.svg");
    let mut description_match = agent("other-agent", "Other Agent", npx("other-agent@1.2.3"));
    description_match["description"] = json!("An adapter for Codex workflows");
    let incompatible = agent(
        "darwin-only",
        "Codex Darwin",
        json!({ "binary": { "darwin-aarch64": {
            "archive": "https://example.test/agent.tar.gz", "cmd": "agent"
        } } }),
    );
    let f = fixture(Some(registry(&[description_match, incompatible, exact])));
    let node = search_node(&["npm"]);
    let result = f
        .catalog
        .search(&node.calls, &json!({ "query": " codex " }))
        .await
        .unwrap();
    assert_eq!(
        result,
        json!({ "agents": [
            {
                "id": "codex-acp", "name": "Codex", "version": "1.2.3",
                "description": "Example ACP agent", "authors": ["OpenAI", "Zed Industries"],
                "license": "Apache-2.0", "website": "https://example.test/codex",
                "repository": "https://example.test/codex/source",
                "icon": "https://example.test/codex.svg",
                "distribution": "npx", "integrity": "registry"
            },
            {
                "id": "other-agent", "name": "Other Agent", "version": "1.2.3",
                "description": "An adapter for Codex workflows", "authors": [],
                "license": null, "website": null, "repository": null, "icon": null,
                "distribution": "npx", "integrity": "registry"
            }
        ] })
    );
}

#[tokio::test]
async fn limits_results_and_reports_declared_checksums() {
    let mut checked = agent("b-agent", "B", binary());
    checked["distribution"]["binary"]["linux-x86_64"]["sha256"] = json!("a".repeat(64));
    let mut agents = vec![agent("c-agent", "C", binary()), checked];
    agents.extend((0..30).map(|n| agent(&format!("z-{n:02}"), "Z", binary())));
    let f = fixture(Some(registry(&agents)));
    let node = search_node(&[]);
    let two = json!({ "query": "", "limit": 2 });
    let result = f.catalog.search(&node.calls, &two).await.unwrap();
    assert_eq!(ids(&result), ["b-agent", "c-agent"]);
    assert_eq!(result["agents"][0]["integrity"], "sha256");
    assert_eq!(result["agents"][1]["integrity"], "registry");
    let all = json!({ "query": "" });
    let result = f.catalog.search(&node.calls, &all).await.unwrap();
    assert_eq!(ids(&result).len(), 20);
}

#[tokio::test]
async fn searches_reuse_an_index_fetched_in_the_last_five_minutes() {
    let f = fixture(Some(registry(&[agent(
        "example-agent",
        "Example",
        npx("@example/acp@1.2.3"),
    )])));
    let node = search_node(&["npm"]);
    let query = json!({ "query": "example" });
    let search = |now| f.catalog.search_at(&node.calls, &query, now);
    let (first, second) = tokio::join!(search(MINUTE), search(MINUTE));
    assert_eq!(first, second);
    assert_eq!(f.requests.load(Ordering::SeqCst), 1);
    search(5 * MINUTE).await.unwrap();
    assert_eq!(f.requests.load(Ordering::SeqCst), 1);
    search(6 * MINUTE).await.unwrap();
    assert_eq!(f.requests.load(Ordering::SeqCst), 2);
    // A clock moved back.
    search(5 * MINUTE).await.unwrap();
    assert_eq!(f.requests.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_failed_download_goes_to_node_and_the_next_search_retries() {
    let f = fixture(None);
    let node = search_node(&["npm"]);
    let query = json!({ "query": "example" });
    let index = registry(&[agent("example-agent", "Example", npx("@example/acp@1.2.3"))]);
    let hand_back = Err(hand_back_because(HandBack::Io));
    assert_eq!(f.catalog.search_at(&node.calls, &query, 1).await, hand_back);
    *f.response.lock().unwrap() = Some(b"not json".to_vec());
    assert_eq!(f.catalog.search_at(&node.calls, &query, 1).await, hand_back);
    assert_eq!(node.tags(), Vec::<String>::new());
    *f.response.lock().unwrap() = Some(index.clone());
    let found = f.catalog.search_at(&node.calls, &query, 1).await.unwrap();
    assert_eq!(ids(&found), ["example-agent"]);
    // A stale index is not served either.
    *f.response.lock().unwrap() = None;
    assert_eq!(
        f.catalog.search_at(&node.calls, &query, 6 * MINUTE).await,
        hand_back
    );
    assert_eq!(f.requests.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn without_node_a_failed_download_leaves_the_cached_index() {
    let f = fixture(None);
    let node = NodeCalls::default();
    node.answer_here(Box::new(|tag, _| {
        let host =
            json!({ "platform": "linux", "architecture": "x64", "packageManagers": ["npm"] });
        (tag == SEARCH_HOST).then(|| std::future::ready(Ok(host)).boxed())
    }));
    let query = json!({ "query": "example" });
    let refused = f.catalog.search_at(&node, &query, 1).await.unwrap_err();
    let Failure::Fail(refused) = refused else {
        panic!("it must not go to Node");
    };
    assert_eq!(refused["reason"], "registry_unavailable");
    let index = registry(&[agent("example-agent", "Example", npx("@example/acp@1.2.3"))]);
    write_cache(&f.catalog.cache_file, &String::from_utf8(index).unwrap()).unwrap();
    let found = f.catalog.search_at(&node, &query, 1).await.unwrap();
    assert_eq!(ids(&found), ["example-agent"]);
    assert_eq!(f.requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn filters_runner_recipes_the_environment_cannot_prepare() {
    let f = fixture(Some(registry(&[
        agent("npm-agent", "Npm", npx("@example/acp@1.2.3")),
        agent(
            "uv-agent",
            "Uv",
            json!({ "uvx": { "package": "uv-agent==1.2.3" } }),
        ),
        agent("binary-agent", "Binary Agent", binary()),
    ])));
    let query = json!({ "query": "" });
    for (managers, expected) in [
        (&[][..], &["binary-agent"][..]),
        (&["uv"][..], &["binary-agent", "uv-agent"][..]),
    ] {
        let node = search_node(managers);
        let result = f.catalog.search(&node.calls, &query).await.unwrap();
        assert_eq!(ids(&result), expected);
    }
}

#[tokio::test]
async fn discards_agents_with_blank_names_unsafe_versions_or_wrong_packages() {
    let mut blank_version = agent("blank-version", "Example", binary());
    blank_version["version"] = json!("\t");
    let mut parent_version = agent("parent-version", "Example", binary());
    parent_version["version"] = json!("..");
    let f = fixture(Some(registry(&[
        agent("blank-name", "   ", binary()),
        blank_version,
        parent_version,
        agent("unpinned", "Example", npx("@example/acp@latest")),
        agent("bad-npx", "Example", npx("example-agent==1.2.3")),
        agent("valid", "Example", binary()),
        agent(
            "valid-at",
            "Example",
            json!({ "uvx": { "package": "minion-code@0.1.44" } }),
        ),
        agent(
            "valid-equals",
            "Example",
            json!({ "uvx": { "package": "fast-agent-acp==0.9.30" } }),
        ),
    ])));
    let node = search_node(&["npm", "uv"]);
    let query = json!({ "query": "" });
    let result = f.catalog.search(&node.calls, &query).await.unwrap();
    assert_eq!(ids(&result), ["valid", "valid-at", "valid-equals"]);
}

#[tokio::test]
async fn node_reloads_each_downloaded_index_once_from_the_shared_cache() {
    let index = registry(&[agent("example-agent", "Example", binary())]);
    let f = fixture(Some(index.clone()));
    let query = json!({ "query": "" });
    // Not connected: the next search still has Node reload it.
    assert_eq!(
        f.catalog.search_at(&NodeCalls::default(), &query, 1).await,
        Err(hand_back_because(HandBack::NodeCall))
    );
    let directory = f.base.path().join("caches/acp-registry");
    assert_eq!(
        std::fs::read(directory.join("registry.json")).unwrap(),
        index
    );
    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);

    let node = search_node(&[]);
    for now in [1, 2, 5 * MINUTE + 1] {
        f.catalog.search_at(&node.calls, &query, now).await.unwrap();
    }
    let reloads: Vec<Value> = node
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|(_, payload)| payload["reloadIndex"].clone())
        .collect();
    assert_eq!(reloads, [json!(true), json!(false), json!(true)]);
}

fn install(base: &Path, path: &str) -> PathBuf {
    let file = base.join("tools").join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "binary").unwrap();
    file
}

#[tokio::test]
async fn uninstalls_only_managed_binaries_and_only_once() {
    let f = fixture(None);
    let base = f.base.path();
    install(base, "example-agent/1.2.3/linux-x86_64/bin/agent");
    install(base, "example-agent/1.2.4/windows-aarch64/agent.exe");
    let other = install(base, "other-agent/1.2.3/linux-x86_64/agent");
    let node = leasing_node();
    let payload = json!({ "agentId": "example-agent" });
    assert_eq!(
        f.catalog.uninstall(&node.calls, &payload).await,
        Ok(json!({ "agentId": "example-agent", "removed": true }))
    );
    assert!(!base.join("tools/example-agent").exists());
    assert!(other.exists());
    assert_eq!(
        node.tags(),
        [
            UNINSTALL_LEASE,
            UNINSTALL_LEASE_RENEW,
            UNINSTALL_LEASE_RELEASE
        ]
    );
    let seen = node.seen.lock().unwrap().clone();
    assert_eq!(seen[0].1["agentId"], "example-agent");
    assert!(
        seen.iter()
            .all(|(_, p)| p["leaseId"] == seen[0].1["leaseId"])
    );
    assert_eq!(
        f.catalog.uninstall(&node.calls, &payload).await,
        Ok(json!({ "agentId": "example-agent", "removed": false }))
    );
}

#[tokio::test]
async fn keeps_managed_package_installs_of_the_same_agent() {
    let f = fixture(None);
    let base = f.base.path();
    install(base, "example-agent/1.2.3/linux-x86_64/agent");
    let package = install(base, "example-agent/1.2.3/npm/bin/agent");
    let node = leasing_node();
    let payload = json!({ "agentId": "example-agent" });
    for removed in [true, false] {
        assert_eq!(
            f.catalog.uninstall(&node.calls, &payload).await,
            Ok(json!({ "agentId": "example-agent", "removed": removed }))
        );
        assert!(package.exists());
        assert!(!base.join("tools/example-agent/1.2.3/linux-x86_64").exists());
    }
}

/// Referenced, just prepared, still installing or not connected: Node gives no lease.
#[tokio::test]
async fn deletes_nothing_without_a_lease() {
    let f = fixture(None);
    let file = install(f.base.path(), "example-agent/1.2.3/linux-x86_64/agent");
    let payload = json!({ "agentId": "example-agent" });
    let refused = Err(hand_back_because(HandBack::Lease));
    let refusing = fake_node(|tag, _| (tag == UNINSTALL_LEASE_RELEASE).then_some(Value::Null));
    assert_eq!(
        f.catalog.uninstall(&refusing.calls, &payload).await,
        refused
    );
    assert_eq!(refusing.tags(), [UNINSTALL_LEASE, UNINSTALL_LEASE_RELEASE]);
    let lapsed = fake_node(|tag, _| {
        Some(if tag == UNINSTALL_LEASE_RENEW {
            json!(false)
        } else {
            Value::Null
        })
    });
    assert_eq!(f.catalog.uninstall(&lapsed.calls, &payload).await, refused);
    let nobody = Arc::new(NodeCalls::default());
    assert_eq!(f.catalog.uninstall(&nobody, &payload).await, refused);
    assert!(file.exists());
}

#[test]
fn deleting_stops_as_soon_as_the_lease_ends() {
    let base = tempfile::tempdir().unwrap();
    for name in ["a", "b", "c"] {
        install(
            base.path(),
            &format!("example-agent/1.2.3/linux-x86_64/{name}"),
        );
    }
    let left = AtomicUsize::new(1);
    let held = || {
        left.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
    };
    let root = base.path().join("tools/example-agent");
    assert!(remove_managed_binaries(&root, &held).is_err());
    let kept = std::fs::read_dir(root.join("1.2.3/linux-x86_64")).unwrap();
    assert_eq!(kept.count(), 2);
}

#[test]
fn a_lease_counts_from_its_last_confirmed_renewal() {
    let held = Held::default();
    assert!(!held.is_held());
    held.set(Some(SystemTime::now()));
    assert!(held.is_held());
    held.set(SystemTime::now().checked_sub(HELD_FOR));
    assert!(!held.is_held());
    // A clock moved back says nothing about the lease's age.
    held.set(SystemTime::now().checked_add(Duration::from_secs(60)));
    assert!(!held.is_held());
}

/// What an archive's link points to is not the agent's.
#[cfg(unix)]
#[test]
fn deletes_links_but_not_what_they_point_to() {
    let base = tempfile::tempdir().unwrap();
    let outside = base.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("kept"), "x").unwrap();
    install(base.path(), "example-agent/1.2.3/linux-x86_64/agent");
    let root = base.path().join("tools/example-agent");
    std::os::unix::fs::symlink(&outside, root.join("1.2.3/linux-x86_64/link")).unwrap();
    assert!(remove_managed_binaries(&root, &|| true).unwrap());
    assert!(!root.exists());
    assert!(outside.join("kept").exists());
}

pub(super) fn golden(method: &str, name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden")
        .join(method)
        .join(name);
    std::fs::read_to_string(path).unwrap()
}

/// Node's cases in `rust/fixtures/golden/<method>` and its answers.
pub(super) fn recorded(method: &str) -> Vec<(Value, Value)> {
    let cases: Vec<Value> = serde_json::from_str(&golden(method, "cases.json")).unwrap();
    let answers: Vec<Value> = golden(method, "node.ndjson")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(cases.len(), answers.len());
    for (case, answer) in cases.iter().zip(&answers) {
        assert_eq!(case["name"], answer["name"]);
        assert_eq!(case["payload"], answer["payload"]);
    }
    cases.into_iter().zip(answers).collect()
}

#[tokio::test]
async fn searches_like_node_in_the_recorded_cases() {
    let method = "server.searchAcpRegistry";
    let index = golden(method, "registry.json").into_bytes();
    for (case, answer) in recorded(method) {
        assert!(is_valid_search(&case["payload"]), "{}", case["name"]);
        let answers = case["registryAnswers"].as_bool().unwrap();
        let f = fixture(answers.then(|| index.clone()));
        let host = case["host"].clone();
        let node = fake_node(move |tag, _| (tag == SEARCH_HOST).then(|| host.clone()));
        let found = f.catalog.search(&node.calls, &case["payload"]).await;
        if answer["exit"].get("err").is_some() {
            // Node words the error itself.
            assert_eq!(
                found,
                Err(hand_back_because(HandBack::Io)),
                "{}",
                case["name"]
            );
        } else {
            assert_eq!(
                json!({ "ok": found.unwrap() }),
                answer["exit"],
                "{}",
                case["name"]
            );
        }
    }
}

pub(super) fn files_in(root: &Path) -> std::collections::BTreeMap<String, String> {
    let mut files = std::collections::BTreeMap::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        let entries: Vec<_> = std::fs::read_dir(&folder).unwrap().collect();
        let name = |path: &Path| {
            let relative = path.strip_prefix(root).unwrap().to_str().unwrap();
            relative.replace('\\', "/")
        };
        if entries.is_empty() {
            files.insert(format!("{}/", name(&folder)), String::new());
        }
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                files.insert(name(&path), std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    files
}

/// Answers in place of Node: with the lease, or with why there is none.
fn alone(refusal: Option<&'static str>) -> Arc<NodeCalls> {
    let calls = Arc::new(NodeCalls::default());
    calls.answer_here(Box::new(move |tag, _| {
        let answer = match (tag, refusal) {
            (UNINSTALL_LEASE, Some(reason)) => Err(vec![CauseReason::Die(json!(reason))]),
            (UNINSTALL_LEASE_RENEW, _) => Ok(json!(true)),
            _ => Ok(Value::Null),
        };
        Some(std::future::ready(answer).boxed())
    }));
    calls
}

#[tokio::test]
async fn uninstalls_like_node_in_the_recorded_cases() {
    uninstall_recorded(false).await;
}

#[tokio::test]
async fn answers_every_recorded_uninstall_without_node() {
    uninstall_recorded(true).await;
}

#[tokio::test]
async fn says_without_node_why_an_agent_was_not_looked_at() {
    let f = fixture(None);
    let payload = json!({ "agentId": "example-agent" });
    let unreadable = alone(Some(REFERENCES_UNREAD));
    let unread = f.catalog.uninstall(&unreadable, &payload);
    let expected = prepare::failure(&install::install_failed(REFERENCES_UNREAD));
    assert_eq!(unread.await, Err(expected));
    let leased = alone(Some("Lease a timed out"));
    let busy = f.catalog.uninstall(&leased, &payload);
    let detail = "ACP Registry agent example-agent is being installed or changed. Try again when that is done.";
    assert_eq!(
        busy.await,
        Err(prepare::failure(&install::install_failed(detail)))
    );
}

async fn uninstall_recorded(is_alone: bool) {
    let method = "server.uninstallAcpRegistryManagedBinary";
    let f = fixture(None);
    let base = f.base.path();
    let tree: Value = serde_json::from_str(&golden(method, "tree.json")).unwrap();
    for (name, contents) in tree["files"].as_object().unwrap() {
        let path = base.join(name);
        if name.ends_with('/') {
            std::fs::create_dir_all(path).unwrap();
        } else {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents.as_str().unwrap()).unwrap();
        }
    }
    for (case, answer) in recorded(method) {
        assert!(is_valid_uninstall(&case["payload"]), "{}", case["name"]);
        let in_use = case["inUse"].as_bool().unwrap();
        if is_alone {
            let node = alone(in_use.then_some(AGENT_IN_USE));
            let removed = f.catalog.uninstall(&node, &case["payload"]).await;
            let expected = match answer["exit"].get("err") {
                Some(error) => {
                    let mut error = error.clone();
                    // The error of the file system is only Node's.
                    error["cause"].as_object_mut().unwrap().remove("cause");
                    Err(Failure::Fail(error))
                }
                None => Ok(answer["exit"]["ok"].clone()),
            };
            assert_eq!(removed, expected, "{}", case["name"]);
            continue;
        }
        // For an agent in use Node gives no lease and answers the request itself.
        let node = if in_use {
            fake_node(|tag, _| (tag == UNINSTALL_LEASE_RELEASE).then_some(Value::Null))
        } else {
            leasing_node()
        };
        let removed = f.catalog.uninstall(&node.calls, &case["payload"]).await;
        let expected = if in_use {
            Err(hand_back_because(HandBack::Lease))
        } else if answer["exit"].get("err").is_some() {
            Err(hand_back_because(HandBack::Io))
        } else {
            Ok(answer["exit"]["ok"].clone())
        };
        assert_eq!(removed, expected, "{}", case["name"]);
    }
    let after: std::collections::BTreeMap<String, String> =
        serde_json::from_str(&golden(method, "tree-after.json")).unwrap();
    assert_eq!(files_in(base), after);
}
