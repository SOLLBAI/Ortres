#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, HashMap};

use pretty_assertions::assert_eq;
use regex::Regex;

use super::super::AgentProfileFile;
use super::*;
use crate::shared_file_turn::StillHeld;

fn golden(file: &str) -> String {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/agentProfiles");
    std::fs::read_to_string(folder.join(file)).unwrap()
}

/// The recording's `<time>` and `<revision>`.
fn masked(text: &str) -> String {
    let time = Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z").unwrap();
    let revision = Regex::new(r#""revision":"[^"]+""#).unwrap();
    let text = time.replace_all(text, "<time>");
    let text = revision.replace_all(&text, r#""revision":"<revision>""#);
    text.into_owned()
}

fn files(directory: &Path) -> BTreeMap<String, String> {
    (std::fs::read_dir(directory).into_iter().flatten())
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            let contents = std::fs::read_to_string(entry.path()).unwrap();
            let name = format!("userdata/agent-profiles/{name}");
            (name, masked(&contents))
        })
        .collect()
}

#[tokio::test]
async fn answers_and_writes_like_node_in_the_recorded_sequence() {
    let home = tempfile::tempdir().unwrap();
    let host = Arc::new(AgentProfilesHost::new(&home.path().join("userdata"), None));
    let cases: Vec<Value> = serde_json::from_str(&golden("cases.json")).unwrap();
    let node = golden("node.ndjson");
    let node: Vec<Value> = (node.lines())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!((cases.len(), node.len()), (20, 20));
    let mut revisions = HashMap::new();
    let mut before = BTreeMap::new();
    for (case, node) in cases.iter().zip(node) {
        let name = case["name"].as_str().unwrap();
        for (file, contents) in case["files"].as_object().into_iter().flatten() {
            std::fs::write(home.path().join(file), contents.as_str().unwrap()).unwrap();
        }
        let mut payload = case["payload"].clone();
        if payload["expectedRevision"] == "<revision>" {
            let id = payload["id"].as_str().unwrap();
            let revision = revisions.get(id).cloned();
            payload["expectedRevision"] = revision.unwrap_or_else(|| json!("<revision>"));
        }
        let method = case["method"].as_str().unwrap();
        assert!(is_valid_input(method, &payload), "{name}");
        let visible = case["visible"].as_bool().unwrap_or(true);
        let answer = match answer(method, &host, &payload, visible).await {
            Ok(answer) => json!({ "ok": answer }),
            Err(Failure::Fail(error)) => json!({ "err": error }),
            Err(failure) => panic!("{name}: {failure:?}"),
        };
        let profile = &answer["ok"]["profile"];
        if let Some(id) = profile["id"].as_str() {
            revisions.insert(id.to_owned(), profile["revision"].clone());
        }
        let answer: Value = serde_json::from_str(&masked(&answer.to_string())).unwrap();
        assert_eq!(answer, node["exit"], "{name}");

        let now = files(&home.path().join("userdata").join("agent-profiles"));
        let mut changed = BTreeMap::new();
        for (file, contents) in &now {
            if before.get(file) != Some(contents) {
                changed.insert(file.clone(), Some(contents.clone()));
            }
        }
        for file in before
            .keys()
            .filter(|file: &&String| !now.contains_key(*file))
        {
            changed.insert(file.clone(), None);
        }
        before = now;
        let expected: BTreeMap<String, Option<String>> =
            serde_json::from_value(node["files"].clone()).unwrap();
        assert_eq!(changed, expected, "{name}");
    }
}

#[tokio::test]
async fn streams_the_profiles_like_node_in_the_recorded_sequence() {
    let recorded = |file: &str| {
        let folder = "../../fixtures/golden/agentProfiles.subscribe";
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join(folder);
        std::fs::read_to_string(folder.join(file)).unwrap()
    };
    let home = tempfile::tempdir().unwrap();
    let directory = home.path().join("agent-profiles");
    std::fs::create_dir_all(&directory).unwrap();
    let write = |files: &Value| {
        for (name, contents) in files.as_object().into_iter().flatten() {
            let path = directory.join(name);
            match contents.as_str() {
                Some(contents) => std::fs::write(path, contents).unwrap(),
                None => std::fs::remove_file(path).unwrap(),
            }
        }
    };
    let host = Arc::new(AgentProfilesHost::new(home.path(), None));
    let cases: Vec<Value> = serde_json::from_str(&recorded("cases.json")).unwrap();
    let node = recorded("node.ndjson");
    assert_eq!((cases.len(), node.lines().count()), (5, 5));
    for (case, node) in cases.iter().zip(node.lines()) {
        let name = case["name"].as_str().unwrap();
        let node: Value = serde_json::from_str(node).unwrap();
        let expected = node["chunks"].as_array().unwrap();
        write(&case["files"]);
        if case["files"].is_object() {
            host.service().await.unwrap().list().await.unwrap();
        }
        let visible = case["visible"].as_bool().unwrap_or(true);
        let mut changes = subscribe(Arc::clone(&host), visible);
        let mut seen = Vec::new();
        while seen.len() < expected.len() {
            let next = tokio::time::timeout(std::time::Duration::from_secs(20), changes.next());
            for mut snapshot in next.await.expect(name).unwrap().unwrap() {
                assert_eq!(
                    snapshot["directory"],
                    json!(directory.to_string_lossy()),
                    "{name}"
                );
                snapshot["directory"] = json!("<directory>");
                seen.push(snapshot);
            }
            if seen.len() == 1 {
                write(&case["during"]);
            }
        }
        assert_eq!(&seen, expected, "{name}");
    }
}

#[tokio::test]
async fn a_subscription_needs_the_scope_that_reads() {
    let home = tempfile::tempdir().unwrap();
    let host = Arc::new(AgentProfilesHost::new(home.path(), None));
    let scopes = Arc::new(vec!["providers:manage".to_owned()]);
    let router = mount_subscription(Router::new(), &scopes, &host);
    let mut session = ortres_protocol::Session::new(Arc::new(router), Vec::new());
    session.handle_value(&json!({
        "_tag": "Request", "id": "1", "tag": AGENT_PROFILES_SUBSCRIBE, "headers": [], "payload": {},
    }));
    let reply = session.next().await.encode();
    let error = &reply["exit"]["cause"][0]["error"];
    assert_eq!(error["requiredPermission"], "orchestration:read", "{reply}");
}

#[tokio::test]
async fn hands_a_subscription_back_when_the_folder_cannot_be_read() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("agent-profiles"), "a file").unwrap();
    let host = Arc::new(AgentProfilesHost::new(home.path(), None));
    let first = subscribe(host, true).next().await;
    assert_eq!(first, Some(Err(hand_back_because(HandBack::Io))));
}

#[tokio::test]
async fn hands_back_when_the_folder_cannot_be_read() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("agent-profiles"), "a file").unwrap();
    let host = Arc::new(AgentProfilesHost::new(home.path(), None));
    let payload = json!({ "name": "Reviewer", "instructions": "" });
    let answered = answer(AGENT_PROFILES_CREATE, &host, &payload, true).await;
    assert_eq!(answered, Err(hand_back_because(HandBack::Io)));
}

#[tokio::test]
async fn a_lost_turn_writes_no_profile() {
    let home = tempfile::tempdir().unwrap();
    let host = Arc::new(AgentProfilesHost::new(home.path(), None));
    let service = host.service().await.unwrap();
    let file = AgentProfileFile {
        fields: AgentProfileFields::default(),
        created_at: String::new(),
        updated_at: String::new(),
        archived_at: None,
    };
    let lost: StillHeld = Arc::new(|| false);
    let written = service.write_profile("reviewer", &file, &lost).await;
    assert!(!written.unwrap_err().written);
    assert!(!Path::new(&service.path_for("reviewer")).exists());
}

#[tokio::test]
async fn a_written_profile_is_never_handed_back() {
    let home = tempfile::tempdir().unwrap();
    let host = Arc::new(AgentProfilesHost::new(home.path(), None));
    let service = host.service().await.unwrap();
    // As when a virus scanner holds the new file.
    let hold = |path: &str| std::fs::remove_file(path).unwrap();
    service.after_write.set(hold).unwrap();
    let payload = json!({ "name": "Reviewer", "instructions": "" });
    let answered = answer(AGENT_PROFILES_CREATE, &host, &payload, true).await;
    let error = json!({
        "_tag": "AgentProfileError",
        "reason": "unavailable",
        "profileId": "reviewer",
    });
    assert_eq!(answered, Err(Failure::Fail(error)));
}

#[test]
fn leaves_inputs_the_contract_rejects_to_node() {
    let long = "x".repeat(65);
    for (tag, payload, valid) in [
        (
            AGENT_PROFILES_CREATE,
            json!({ "name": " a ", "instructions": "" }),
            true,
        ),
        (AGENT_PROFILES_CREATE, json!({ "name": "a" }), false),
        (
            AGENT_PROFILES_CREATE,
            json!({ "name": " ", "instructions": "" }),
            false,
        ),
        (
            AGENT_PROFILES_CREATE,
            json!({ "name": long, "instructions": "" }),
            false,
        ),
        (
            AGENT_PROFILES_CREATE,
            json!({ "name": "a", "instructions": "", "icon": null }),
            false,
        ),
        (
            AGENT_PROFILES_CREATE,
            json!({ "name": "a", "instructions": "", "runtimeMode": "x" }),
            false,
        ),
        (
            AGENT_PROFILES_UPDATE,
            json!({ "name": "a", "instructions": "", "id": "a", "expectedRevision": "r" }),
            true,
        ),
        (
            AGENT_PROFILES_UPDATE,
            json!({ "name": "a", "instructions": "", "id": "a" }),
            false,
        ),
        (
            AGENT_PROFILES_UPDATE,
            json!({ "name": "a", "instructions": "", "id": "../a", "expectedRevision": "r" }),
            false,
        ),
        (
            AGENT_PROFILES_SET_ARCHIVED,
            json!({ "id": "a", "archived": true }),
            true,
        ),
        (AGENT_PROFILES_SET_ARCHIVED, json!({ "id": "a" }), false),
        (AGENT_PROFILES_DELETE, json!({ "id": "a" }), true),
        (AGENT_PROFILES_DELETE, json!({ "id": "con" }), false),
        (AGENT_PROFILES_DELETE, Value::Null, false),
        (AGENT_PROFILES_SUBSCRIBE, json!({ "id": "a" }), true),
        (AGENT_PROFILES_SUBSCRIBE, json!([]), false),
    ] {
        assert_eq!(is_valid_input(tag, &payload), valid, "{tag} {payload}");
    }
}
