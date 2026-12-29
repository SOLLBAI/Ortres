//! Against what Node answered and stored (rust/fixtures/golden/connect/node.json).

use pretty_assertions::assert_eq;

use super::*;

const DISABLED: &str = r#"{"ok":true,"endpointRuntimeStatus":{"status":"disabled"}}"#;

fn reply(answer: Result<String, ConnectRefusal>) -> (u16, String) {
    match answer {
        Ok(body) => (200, body),
        Err(refusal) => (refusal.status.as_u16(), refusal.body().to_string()),
    }
}

fn link(state: &LinkState, sent: &str) -> (u16, String) {
    let payload: Value = serde_json::from_str(sent).unwrap();
    let Some(config) = RelayConfig::decode(payload.as_object().unwrap()) else {
        return (400, String::new());
    };
    reply(
        config
            .check()
            .and_then(|()| state.make_way(&config, true))
            .and_then(|()| state.store(&config))
            .map(|()| DISABLED.to_owned()),
    )
}

#[test]
fn stores_and_removes_a_link_as_node_does() {
    let golden: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/golden/connect/node.json"
    ))
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(ServerSecretStore::open(dir.path()).unwrap());
    let state = LinkState::new(Arc::clone(&secrets));
    let mut asked = 0;
    for step in golden["steps"].as_array().unwrap() {
        let name = step["name"].as_str().unwrap();
        let path = step["path"].as_str().unwrap();
        if !path.starts_with("/api/connect/") {
            continue;
        }
        for (secret, value) in step["secrets"].as_object().into_iter().flatten() {
            match value.as_str() {
                Some(value) => secrets.set(secret, value.as_bytes()).unwrap(),
                None => secrets.remove(secret).unwrap(),
            }
        }
        // A folder in place of the file is a secret that cannot be read.
        let mut hidden = Vec::new();
        for secret in step["unreadable"].as_array().into_iter().flatten() {
            let secret = secret.as_str().unwrap();
            let held = secrets.get(secret).unwrap();
            secrets.remove(secret).unwrap();
            let path = dir.path().join(format!("{secret}.bin"));
            std::fs::create_dir(&path).unwrap();
            hidden.push((secret, held, path));
        }
        let (status, body) = match path {
            "/api/connect/relay-config" => link(&state, step["sent"].as_str().unwrap()),
            "/api/connect/unlink" => reply(state.clear().map(|()| DISABLED.to_owned())),
            _ => reply(state.read(None, None).map(|mut state| {
                // The route knows the scopes of who asks.
                state["linkableHere"] = json!(true);
                state.to_string()
            })),
        };
        for (secret, held, path) in hidden {
            std::fs::remove_dir(path).unwrap();
            if let Some(held) = held {
                secrets.set(secret, &held).unwrap();
            }
        }
        // Node asked the relay about the tunnel once the link was stored, and there is none.
        if name != "link.tunnel" {
            assert_eq!(json!(status), step["status"], "{name}");
            assert_eq!(Some(body.as_str()), step["answer"].as_str(), "{name}");
        }
        for (secret, value) in step["wrote"].as_object().unwrap() {
            let stored = secrets.get(secret).unwrap();
            assert_eq!(
                stored.as_deref(),
                value.as_str().map(str::as_bytes),
                "{name}: {secret}"
            );
        }
        asked += 1;
    }
    assert!(asked > 25, "{asked}");
}

#[test]
fn only_the_link_that_the_relay_refused_is_marked() {
    let secrets = Arc::new(ServerSecretStore::in_memory());
    let state = LinkState::new(Arc::clone(&secrets));
    assert!(!state.mark_revoked("test-1").unwrap());
    secrets
        .set(RELAY_ENVIRONMENT_CREDENTIAL_SECRET, b"test-2")
        .unwrap();
    assert!(!state.mark_revoked("test-1").unwrap());
    assert_eq!(secrets.get(CLOUD_LINK_REVOKED).unwrap(), None);
    assert!(state.mark_revoked("test-2").unwrap());
    assert!(secrets.get(CLOUD_LINK_REVOKED).unwrap().is_some());
}

#[test]
fn a_check_older_than_the_tunnel_is_left_out() {
    let secrets = Arc::new(ServerSecretStore::in_memory());
    let state = LinkState::new(Arc::clone(&secrets));
    let read = |check: &Value| {
        let Ok(state) = state.read(Some(check), Some("a.example.test")) else {
            panic!("the state was not read");
        };
        (
            state.get("reachability").cloned(),
            state.get("tunnelHostname").cloned(),
        )
    };
    let not_linked = json!({ "status": "unreachable", "cause": "not_linked" });
    let other = json!({ "status": "unreachable", "cause": "other" });
    assert_eq!(read(&not_linked), (Some(not_linked.clone()), None));
    secrets.set(CLOUD_ENDPOINT_RUNTIME_CONFIG, b"{}").unwrap();
    let hostname = Some(json!("a.example.test"));
    assert_eq!(read(&not_linked), (None, hostname.clone()));
    assert_eq!(read(&other), (Some(other.clone()), hostname));
}

fn config(user: &str, issuer: &str) -> RelayConfig {
    let golden: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/golden/connect/node.json"
    ))
    .unwrap();
    let steps = golden["steps"].as_array().unwrap();
    let sent = steps.iter().find(|step| step["name"] == "link").unwrap()["sent"]
        .as_str()
        .unwrap();
    let mut payload: Value = serde_json::from_str(sent).unwrap();
    payload["cloudUserId"] = json!(user);
    payload["relayIssuer"] = json!(issuer);
    payload["environmentCredential"] = json!(format!("credential-of-{user}"));
    payload["endpointRuntime"] = json!({
        "providerKind": "cloudflare_tunnel",
        "connectorToken": format!("token-of-{user}"),
        "tunnelId": user,
    });
    RelayConfig::decode(payload.as_object().unwrap()).unwrap()
}

/// What this server holds of the link after a crash that let only the first `done` writes through.
fn crashed_after(
    prepare: impl Fn(&LinkState),
    writes: &[Write<'_>],
    done: usize,
) -> (LinkState, Arc<ServerSecretStore>) {
    let secrets = Arc::new(ServerSecretStore::in_memory());
    let state = LinkState::new(Arc::clone(&secrets));
    prepare(&state);
    state.write_all(&writes[..done]).unwrap();
    (state, secrets)
}

fn relink(state: &LinkState, config: &RelayConfig) {
    assert!(state.make_way(config, true).is_ok());
    assert!(state.store(config).is_ok());
}

fn assert_linked(state: &LinkState, user: &str) {
    let account = state.account().unwrap().unwrap();
    assert_eq!(account.cloud_user_id, user);
    assert_eq!(account.credential, format!("credential-of-{user}"));
    let tunnel = StoredTunnel::decode(&state.stored_tunnel().unwrap().unwrap()).unwrap();
    assert_eq!(tunnel.config.tunnel_id.as_deref(), Some(user));
    assert_eq!(state.text(CLOUD_LINK_REVOKED).unwrap(), None);
}

#[test]
fn a_crash_in_the_middle_of_a_link_starts_no_tunnel_and_the_next_link_finishes_it() {
    let (old, new) = (
        config("user", "https://old.example.test"),
        config("user", "https://new.example.test"),
    );
    let writes = store_writes(&new);
    for done in 0..=writes.len() {
        let (state, _) = crashed_after(|state| relink(state, &old), &writes, done);
        let tunnel = state.stored_tunnel().unwrap();
        // Up to the second write the old link is whole, and after the last one the new one is.
        assert_eq!(tunnel.is_some(), done < 2 || done == writes.len(), "{done}");
        relink(&state, &new);
        assert_linked(&state, "user");
    }
}

#[test]
fn a_crash_in_the_middle_of_a_revoked_link_can_still_be_linked_over() {
    let (old, new) = (
        config("old", "https://issuer.example.test"),
        config("new", "https://issuer.example.test"),
    );
    let writes = drop_revoked_writes(true);
    for done in 0..=writes.len() {
        let prepare = |state: &LinkState| {
            relink(state, &old);
            state.set_desired(DesiredLink::Managed).unwrap();
            assert!(state.mark_revoked("credential-of-old").unwrap());
        };
        let (state, _) = crashed_after(prepare, &writes, done);
        // The old account's wish is never carried out for the new one.
        assert_eq!(state.desired().unwrap().is_some(), done == 0, "{done}");
        relink(&state, &new);
        assert_linked(&state, "new");
        assert_eq!(state.desired().unwrap(), None);
    }
}

#[test]
fn a_crash_in_the_middle_of_an_unlink_never_links_again() {
    let linked = config("user", "https://issuer.example.test");
    for done in 1..=CLEAR_WRITES.len() {
        let prepare = |state: &LinkState| {
            relink(state, &linked);
            state.set_desired(DesiredLink::Managed).unwrap();
        };
        let (state, secrets) = crashed_after(prepare, &CLEAR_WRITES, done);
        assert_eq!(state.desired().unwrap(), None);
        assert_eq!(state.stored_tunnel().unwrap().is_some(), done < 2, "{done}");
        assert!(state.clear().is_ok());
        for (name, _) in CLEAR_WRITES {
            assert_eq!(secrets.get(name).unwrap(), None, "{name}");
        }
    }
}
