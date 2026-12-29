//! Against what Node answered (rust/fixtures/golden/connect/node.json), one step after another.

use std::sync::atomic::{AtomicBool, Ordering};

use pretty_assertions::assert_eq;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey};

use super::*;
use crate::auth::environment_auth::tests::{Fixture, Options, fixture};
use crate::auth_mtls_pki::der_to_pem;
use crate::auth_utils::base64_url_decode;

fn golden() -> Value {
    serde_json::from_str(include_str!(
        "../../../../fixtures/golden/connect/node.json"
    ))
    .unwrap()
}

/// The PEMs of the key whose 32 bytes are all `byte`, as Node stores a pair.
pub fn stored_pair(byte: u8) -> (Vec<u8>, Vec<u8>) {
    let seed = [byte; 32];
    let public_key = Ed25519KeyPair::from_seed_unchecked(&seed)
        .unwrap()
        .public_key()
        .as_ref()
        .to_vec();
    let der = |prefix: &str, key: &[u8]| [hex::decode(prefix).unwrap(), key.to_vec()].concat();
    let pair = json!({
        "privateKey": der_to_pem("PRIVATE KEY", &der("302e020100300506032b657004220420", &seed)),
        "publicKey": der_to_pem("PUBLIC KEY", &der("302a300506032b6570032100", &public_key)),
    });
    (pair.to_string().into_bytes(), public_key)
}

struct Connect {
    credentials: ConnectCredentials,
    secrets: Arc<ServerSecretStore>,
    requires_approval: Arc<AtomicBool>,
    environment_key: Vec<u8>,
    dir: tempfile::TempDir,
    _auth: Fixture,
}

async fn connect(golden: &Value) -> Connect {
    let auth = fixture(Options::default()).await;
    let now_ms = golden["now"].as_i64().unwrap();
    auth.now_ms.store(now_ms, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(ServerSecretStore::open(dir.path().join("secrets")).unwrap());
    let byte = u8::try_from(golden["environmentKeyByte"].as_u64().unwrap()).unwrap();
    let (pair, environment_key) = stored_pair(byte);
    secrets.set("cloud-link-ed25519-key-pair", &pair).unwrap();
    let requires_approval = Arc::new(AtomicBool::new(false));
    let (asked, descriptor) = (Arc::clone(&requires_approval), golden["descriptor"].clone());
    let sources = ConnectSources {
        requires_approval: Arc::new(move || Some(asked.load(Ordering::SeqCst))),
        descriptor: Arc::new(move || {
            let descriptor = descriptor.clone();
            async move { Some(descriptor) }.boxed()
        }),
        now: Arc::new(move || now_ms),
    };
    let environment_id = golden["environmentId"].as_str().unwrap().to_owned();
    let credentials = ConnectCredentials::open(
        auth.auth.clone(),
        Arc::clone(&secrets),
        environment_id,
        sources,
    );
    let Ok(credentials) = credentials else {
        panic!("Connect did not open");
    };
    Connect {
        credentials,
        secrets,
        requires_approval,
        environment_key,
        dir,
        _auth: auth,
    }
}

/// Makes the changes that the recording made before a step.
fn change(secrets: &ServerSecretStore, step: &Value) {
    for (name, value) in step["secrets"].as_object().into_iter().flatten() {
        match value.as_str() {
            Some(value) => secrets.set(name, value.as_bytes()).unwrap(),
            None => secrets.remove(name).unwrap(),
        }
    }
}

/// The proof of a reply, with what differs in every run masked.
fn opened(proof: &str, public_key: &[u8]) -> String {
    let (signed, signature) = proof.rsplit_once('.').unwrap();
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(signed.as_bytes(), &base64_url_decode(signature).unwrap())
        .unwrap();
    let (header, payload) = signed.split_once('.').unwrap();
    let read = |part: &str| -> Value {
        serde_json::from_slice(&base64_url_decode(part).unwrap()).unwrap()
    };
    let mut payload = read(payload);
    mask(&mut payload, "jti");
    mask(&mut payload, "credential");
    json!({ "header": read(header), "payload": payload }).to_string()
}

fn mask(value: &mut Value, name: &str) {
    if let Some(field) = value.get_mut(name) {
        *field = json!(format!("{{{{{name}}}}}"));
    }
}

#[tokio::test]
async fn answers_the_relay_as_node_does() {
    let golden = golden();
    let connect = connect(&golden).await;
    let mut asked = 0;
    for step in golden["steps"].as_array().unwrap() {
        let name = step["name"].as_str().unwrap();
        let request = match step["path"].as_str().unwrap() {
            "/api/t3-connect/health" => RelayRequest::Health,
            "/api/t3-connect/mint-credential" => RelayRequest::Mint,
            _ => continue,
        };
        change(&connect.secrets, step);
        if let Some(required) = step["requireApproval"].as_bool() {
            connect.requires_approval.store(required, Ordering::SeqCst);
        }
        if name.starts_with("route.") {
            continue;
        }
        // A folder in place of the file is a secret that cannot be read.
        let mut hidden = Vec::new();
        for secret in step["unreadable"].as_array().into_iter().flatten() {
            let secret = secret.as_str().unwrap();
            let held = connect.secrets.get(secret).unwrap().unwrap();
            connect.secrets.remove(secret).unwrap();
            let path = connect.dir.path().join(format!("secrets/{secret}.bin"));
            std::fs::create_dir(&path).unwrap();
            hidden.push((secret, held, path));
        }
        let sent: Value = serde_json::from_str(step["sent"].as_str().unwrap()).unwrap();
        // The route trims it, as the payload schema of Node does.
        let proof = sent["proof"].as_str().unwrap().trim().to_owned();
        let answer = connect.credentials.answer(request, proof).await;
        for (secret, held, path) in hidden {
            std::fs::remove_dir(path).unwrap();
            connect.secrets.set(secret, &held).unwrap();
        }
        let (status, mut body) = match answer {
            Ok(body) => (200, body),
            Err(refusal) => (refusal.status.as_u16(), refusal.body()),
        };
        assert_eq!(json!(status), step["status"], "{name}");
        if let Some(proof) = body["proof"].as_str() {
            let opened = opened(proof, &connect.environment_key);
            assert_eq!(Some(opened.as_str()), step["proof"].as_str(), "{name}");
        }
        mask(&mut body, "credential");
        mask(&mut body, "proof");
        assert_eq!(
            Some(body.to_string().as_str()),
            step["answer"].as_str(),
            "{name}"
        );
        for (secret, value) in step["wrote"].as_object().unwrap() {
            let stored = connect.secrets.get(secret).unwrap();
            assert_eq!(
                stored.as_deref(),
                value.as_str().map(str::as_bytes),
                "{name}"
            );
        }
        asked += 1;
    }
    assert!(asked > 60, "{asked}");
}

#[tokio::test]
async fn one_proof_is_answered_once_however_often_it_comes_at_a_time() {
    let golden = golden();
    let connect = connect(&golden).await;
    let step = golden["steps"].as_array().unwrap();
    let step = step.iter().find(|step| step["name"] == "mint").unwrap();
    let linked = golden["steps"].as_array().unwrap();
    change(
        &connect.secrets,
        linked.iter().find(|step| step["name"] == "health").unwrap(),
    );
    let sent: Value = serde_json::from_str(step["sent"].as_str().unwrap()).unwrap();
    let proof = sent["proof"].as_str().unwrap();
    let answers = futures::future::join_all((0..8).map(|_| {
        connect
            .credentials
            .answer(RelayRequest::Mint, proof.to_owned())
    }))
    .await;
    let statuses = answers.iter().map(|answer| match answer {
        Ok(_) => 200,
        Err(refusal) => refusal.status.as_u16(),
    });
    let statuses: Vec<u16> = statuses.collect();
    // Two that each spend one half of the proof refuse each other, as in Node.
    assert!(statuses.iter().filter(|status| **status == 200).count() <= 1);
    assert!(statuses.iter().all(|status| matches!(status, 200 | 409)));
}

#[test]
fn an_approval_setting_that_cannot_be_read_is_no_answer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let read = approval_in(path.clone());
    assert_eq!(read(), Some(false));
    for (settings, expected) in [
        ("{}", Some(false)),
        (r#"{ "requireConnectDeviceApproval": true, }"#, Some(true)),
        (r#"{"requireConnectDeviceApproval":false}"#, Some(false)),
        (r#"{"requireConnectDeviceApproval":"yes"}"#, None),
        ("[]", None),
        ("{", None),
    ] {
        std::fs::write(&path, settings).unwrap();
        assert_eq!(read(), expected, "{settings}");
    }
}
