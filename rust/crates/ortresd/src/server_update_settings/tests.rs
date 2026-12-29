#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use ortres_protocol::Session;
use pretty_assertions::assert_eq;

use super::*;
use crate::methods::{is_local, may_hand_back};
use crate::shared_file_turn::tests::FakeNode;
use crate::vcs_write::WRITE_RELEASE;

const RECORDED: &str =
    include_str!("../../../../fixtures/golden/server.updateSettings/node.ndjson");
const EVERYTHING: SettingsClient = SettingsClient {
    secret_references: true,
    http_usage_limit_sources: true,
};
const MARK: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

struct Files(tempfile::TempDir);

impl Files {
    fn new(settings: &str, secrets: &Value) -> Self {
        let files = Self(tempfile::tempdir().unwrap());
        std::fs::write(files.path(), settings).unwrap();
        std::fs::create_dir(files.secrets_dir()).unwrap();
        for (name, value) in secrets.as_object().into_iter().flatten() {
            files.set_secret(name, value.as_str().unwrap());
        }
        files
    }

    fn path(&self) -> PathBuf {
        self.0.path().join("settings.json")
    }

    fn secrets_dir(&self) -> PathBuf {
        self.0.path().join("secrets")
    }

    fn set_secret(&self, name: &str, value: &str) {
        std::fs::write(self.secrets_dir().join(format!("{name}.bin")), value).unwrap();
    }

    fn target(&self, client: SettingsClient) -> Target {
        Target {
            settings_path: self.path(),
            client,
        }
    }

    /// The file, and every file of the store.
    fn read(&self) -> Value {
        let secrets: BTreeMap<String, String> = std::fs::read_dir(self.secrets_dir())
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy();
                let name = name.strip_suffix(".bin").unwrap_or(&name).to_owned();
                (name, std::fs::read_to_string(&path).unwrap())
            })
            .collect();
        json!({ "file": std::fs::read_to_string(self.path()).unwrap(), "secrets": secrets })
    }
}

fn recorded() -> Vec<Value> {
    RECORDED
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

async fn call(files: &Files, scopes: &[&str], node: &FakeNode, case: &Value) -> Value {
    let scopes: Vec<String> = scopes.iter().map(|&scope| scope.to_owned()).collect();
    let client = SettingsClient {
        secret_references: case["client"]["secretReferences"] == true,
        http_usage_limit_sources: case["client"]["httpUsageLimitSources"] == true,
    };
    let settings = SettingsSource {
        path: files.path(),
        managed_policy: false,
    };
    let router = route(Router::new(), &scopes, &node.calls, &settings, client);
    let mut session = Session::new(Arc::new(router), Vec::new());
    session.handle_value(&json!({
        "_tag": "Request", "id": "1", "tag": UPDATE_SETTINGS, "headers": [],
        "payload": case["payload"],
    }));
    session.next().await.encode()["exit"].clone()
}

#[tokio::test]
async fn changes_the_settings_and_answers_as_node_does() {
    let node = FakeNode::new();
    let mut wrong = Vec::new();
    for case in recorded() {
        let files = Files::new(
            case["before"]["file"].as_str().unwrap(),
            &case["before"]["secrets"],
        );
        let scopes: Vec<&str> = match case["scopes"].as_array() {
            Some(scopes) => scopes.iter().map(|scope| scope.as_str().unwrap()).collect(),
            None => vec![
                "settings:write",
                "providers:manage",
                "access:write",
                "orchestration:operate",
            ],
        };
        if !is_valid_input(&case["payload"]) {
            wrong.push(format!("{}: not taken", case["name"]));
            continue;
        }
        let exit = call(&files, &scopes, &node, &case).await;
        // As text, so that the order of the keys counts.
        for (what, ours, theirs) in [
            ("answer", exit.to_string(), case["exit"].to_string()),
            ("files", files.read().to_string(), case["after"].to_string()),
        ] {
            if ours != theirs {
                wrong.push(format!(
                    "{} ({what})\n  ours   {ours}\n  node's {theirs}",
                    case["name"]
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn update(payload: &Value) -> Update {
    Update::read(payload).unwrap()
}

fn held() -> StillHeld {
    Arc::new(|| true)
}

#[test]
fn hands_back_what_node_refuses_or_only_node_can_read_and_changes_nothing() {
    let folded = |mut settings: Value| {
        settings["projectSettingsFolded"] = json!(true);
        settings.to_string()
    };
    let plain = folded(json!({ "cloudSpeechCredentials": { "openai": MARK } }));
    let patch = json!({ "patch": { "cloudSpeechCredentials": { "openai": "fake-new" } } });
    let provider = |kind: &str, config: Value| {
        json!({ "patch": { "cloudSpeechCredentials": { "openai": "fake-new" }, "secretProviders": {
            "vault": { "kind": kind, "label": "Vault", "config": config },
        } } })
    };
    let instance = json!({ "driver": "codex", "enabled": false });
    for (settings, payload) in [
        // Not folded yet, unreadable, or from a newer build.
        ("{}".to_owned(), patch.clone()),
        ("{".to_owned(), patch.clone()),
        (folded(json!({ "fromANewerBuild": 1 })), patch.clone()),
        // An inline secret, which Node moves on load.
        (
            folded(json!({ "cloudSpeechCredentials": { "openai": "fake-inline" } })),
            patch.clone(),
        ),
        (
            plain.clone(),
            provider("not_loaded", json!({ "account": "fake" })),
        ),
        (
            plain.clone(),
            provider("one_password", json!({ "account": "-x" })),
        ),
        (plain.clone(), provider("one_password", json!({}))),
        (
            folded(json!({ "providerInstances": { "codex": instance } })),
            json!({
                "patch": {},
                "providerInstanceMutation": {
                    "operation": "create", "instanceId": "codex", "instance": instance,
                },
            }),
        ),
    ] {
        let files = Files::new(&settings, &json!({ "voice-cloud-openai": "fake-old" }));
        let before = files.read();
        let answer = apply(&update(&payload), &files.target(EVERYTHING), &held());
        assert_eq!(answer, Err(unsupported()), "{settings} {payload}");
        assert_eq!(files.read(), before, "{settings} {payload}");
    }
}

#[test]
fn a_lock_lost_at_any_step_leaves_no_half_of_the_change() {
    let settings = json!({
        "cloudSpeechCredentials": { "openai": MARK, "xai": MARK },
        "projectSettingsFolded": true,
    })
    .to_string();
    let secrets = json!({ "voice-cloud-openai": "fake-openai", "voice-cloud-xai": "fake-xai" });
    let change = update(&json!({ "patch": { "cloudSpeechCredentials": {
        "openai": "fake-new", "xai": "",
    } } }));
    // Asked before each secret and before the file.
    for steps in 0..3 {
        let files = Files::new(&settings, &secrets);
        let before = files.read();
        let asked = AtomicUsize::new(0);
        let still_held: StillHeld = Arc::new(move || asked.fetch_add(1, Ordering::SeqCst) < steps);
        let answer = apply(&change, &files.target(EVERYTHING), &still_held);
        assert_eq!(answer, Err(hand_back_because(HandBack::Lease)), "{steps}");
        assert_eq!(files.read(), before, "{steps}");
    }
}

#[test]
fn a_file_that_cannot_be_written_puts_the_secrets_back() {
    let settings = json!({
        "cloudSpeechCredentials": { "openai": MARK },
        "projectSettingsFolded": true,
    })
    .to_string();
    let files = Files::new(&settings, &json!({ "voice-cloud-openai": "fake-openai" }));
    let change = update(&json!({ "patch": { "cloudSpeechCredentials": {
        "openai": "fake-new", "xai": "fake-xai",
    } } }));
    let path = files.path();
    let asked = AtomicUsize::new(0);
    // The last question comes right before the file is written: a folder now stands in its place.
    let still_held: StillHeld = Arc::new(move || {
        if asked.fetch_add(1, Ordering::SeqCst) == 2 {
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
        }
        true
    });
    let answer = apply(&change, &files.target(EVERYTHING), &still_held);
    assert_eq!(answer, Err(io_failed()));
    std::fs::remove_dir(files.path()).unwrap();
    std::fs::write(files.path(), &settings).unwrap();
    assert_eq!(
        files.read(),
        json!({ "file": settings, "secrets": { "voice-cloud-openai": "fake-openai" } })
    );
}

#[test]
fn a_roll_back_leaves_a_secret_somebody_saved_since() {
    let files = Files::new("{}", &json!({ "a": "fake-a", "b": "fake-b" }));
    let store = ServerSecretStore::open(files.secrets_dir()).unwrap();
    let change = |name: &str, value: Option<&str>| secrets::SecretChange {
        secret_name: name.to_owned(),
        value: value.map(|value| value.as_bytes().to_vec()),
        provider_instance_id: None,
        environment_variable: None,
        stale: false,
    };
    let changes = [change("a", Some("fake-a2")), change("b", None)];
    let Ok(written) = secrets::apply(&store, &changes, &*held()) else {
        panic!("not written");
    };
    files.set_secret("a", "fake-a3");
    written.roll_back(&store);
    assert_eq!(
        files.read()["secrets"],
        json!({ "a": "fake-a3", "b": "fake-b" })
    );
}

#[tokio::test]
async fn writes_only_while_it_holds_nodes_lock() {
    let mut node = FakeNode::new();
    let files = Files::new(r#"{ "projectSettingsFolded": true }"#, &json!({}));
    let before = files.read();
    let payload = json!({ "patch": { "cloudSpeechCredentials": { "openai": "fake-new" } } });
    let nodes_write = Arc::clone(&node.settings).lock_owned().await;
    let change = |node: &FakeNode| {
        answer(
            Arc::clone(&node.calls),
            files.target(EVERYTHING),
            update(&payload),
        )
    };
    let mut changing = Box::pin(change(&node));
    tokio::select! {
        _ = &mut changing => panic!("wrote during Node's write"),
        () = node.saw("vcsWriteLease settings") => {}
    }
    assert_eq!(files.read(), before);
    drop(nodes_write);
    changing.await.unwrap();
    // Node has read both again, and told its subscribers, by the time it answers this.
    node.saw(WRITE_RELEASE).await;
    assert!(node.settings.try_lock().is_ok());
    let saved = files.read();
    assert_eq!(
        saved["secrets"],
        json!({ "voice-cloud-openai": "fake-new" })
    );

    node.refuse(true);
    let refused = change(&node).await;
    assert_eq!(refused, Err(hand_back_because(HandBack::Lease)));
    assert_eq!(files.read(), saved);
}

#[tokio::test]
async fn leaves_a_managed_server_to_node() {
    let node = FakeNode::new();
    let files = Files::new(r#"{ "projectSettingsFolded": true }"#, &json!({}));
    let before = files.read();
    let settings = SettingsSource {
        path: files.path(),
        managed_policy: true,
    };
    let scopes = ["settings:write".to_owned()];
    let router = route(Router::new(), &scopes, &node.calls, &settings, EVERYTHING);
    let mut session = Session::new(Arc::new(router), Vec::new());
    session.handle_value(&json!({
        "_tag": "Request", "id": "1", "tag": UPDATE_SETTINGS, "headers": [],
        "payload": { "patch": { "defaultAutoPull": true } },
    }));
    let exit = session.next().await.encode()["exit"].clone();
    assert_eq!(exit["_tag"], "Failure", "{exit}");
    assert_eq!(files.read(), before);
}

#[test]
fn knows_an_update_that_names_device_hosts() {
    let of = |hosts: Value| json!({ "patch": { "deviceHosts": hosts } });
    let host = json!({ "kind": "ssh", "id": "a", "label": "A", "target": "a.test" });
    assert!(update(&of(json!([host]))).names_device_hosts());
    assert!(!update(&of(json!([]))).names_device_hosts());
    assert!(!update(&json!({ "patch": {} })).names_device_hosts());
}

#[test]
fn takes_only_what_node_decodes_and_this_build_knows() {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    let taken = |payload: Value| {
        let request = json!({
            "_tag": "Request", "id": "1", "tag": UPDATE_SETTINGS, "payload": payload, "headers": [],
        });
        is_local(&request, &session)
    };
    assert!(may_hand_back(UPDATE_SETTINGS));
    assert!(taken(json!({ "patch": {} })));
    assert!(taken(
        json!({ "patch": { "deviceHosts": [], "environmentIcon": null } })
    ));
    for payload in [
        json!(null),
        json!({}),
        json!({ "patch": null }),
        json!({ "patch": {}, "later": 1 }),
        json!({ "patch": {}, "providerInstanceMutation": null }),
        json!({ "patch": {}, "providerInstanceMutation": { "operation": "remove" } }),
        json!({ "patch": {}, "providerInstanceMutation": {
            "operation": "upsert", "instanceId": "codex",
            "instance": { "driver": "codex", "later": 1 },
        } }),
        // A name only Node may know, or one it does not let a client set.
        json!({ "patch": { "later": 1 } }),
        json!({ "patch": { "modelUsage": [] } }),
        json!({ "patch": { "projectSettingsFolded": false } }),
        json!({ "patch": { "storageCleanup": { "later": 1 } } }),
        json!({ "patch": { "defaultAutoPull": null } }),
        json!({ "patch": { "defaultAutoPull": "yes" } }),
        json!({ "patch": { "worktreeCleanup": { "mode": "custom" } } }),
        json!({ "patch": { "favorites": null } }),
        // JavaScript moves these keys to the front.
        json!({ "patch": { "usageModelAliases": { "b": "x", "1": "y" } } }),
        json!({ "patch": { "deviceHosts": [{ "id": "a", "label": "A", "hostname": "a" }] } }),
    ] {
        assert!(!taken(payload.clone()), "{payload}");
    }
}

/// The keys of `ClientServerSettingsPatch`: those of `ServerSettingsPatch` a client may send.
#[test]
fn knows_the_patch_fields_of_the_contract() {
    let source = include_str!("../../../../../packages/contracts/src/settings.ts");
    let (_, fields) = source
        .split_once("export const ServerSettingsPatch = Schema.Struct({")
        .unwrap();
    let (fields, client) = fields.split_once("\n});").unwrap();
    let (_, omitted) = client
        .split_once("export const ClientServerSettingsPatch = ")
        .unwrap();
    let (omitted, _) = omitted.split_once(';').unwrap();
    let mut theirs: Vec<&str> = fields
        .lines()
        .filter_map(|line| line.strip_prefix("  ")?.split_once(':'))
        .map(|(name, _)| name)
        .filter(|name| !name.is_empty() && name.chars().all(char::is_alphanumeric))
        .filter(|name| !omitted.contains(&format!("\"{name}\"")))
        .collect();
    let mut ours: Vec<&str> = crate::server_settings_codec::patch::patch_fields().collect();
    theirs.sort_unstable();
    ours.sort_unstable();
    assert_eq!(ours, theirs);
}
