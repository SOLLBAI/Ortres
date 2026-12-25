//! `device.easAccount` and `device.simlockIdentity` against Node's recorded answers.

use std::sync::Mutex;

use pretty_assertions::assert_eq;

use super::*;
use crate::device_simlock_identity::{self, DEVICE_SIMLOCK_IDENTITY};

/// The cases of `method` with what Node answered.
pub(crate) fn golden_cases(method: &str) -> Vec<(Value, Value)> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden");
    let read = |file: &str| std::fs::read_to_string(folder.join(method).join(file)).unwrap();
    let cases: Vec<Value> = serde_json::from_str(&read("cases.json")).unwrap();
    let node = read("node.ndjson");
    let lines: Vec<Value> = node
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(cases.len(), lines.len());
    let pairs: Vec<_> = cases.into_iter().zip(lines).collect();
    assert!(
        pairs
            .iter()
            .all(|(case, line)| case["name"] == line["name"])
    );
    pairs
}

pub(crate) fn is_hand_back(failure: Failure) -> bool {
    let Failure::Die(defect) = failure else {
        return false;
    };
    let Failure::Die(other) = hand_back_because(HandBack::Other) else {
        return false;
    };
    defect["_tag"] == other["_tag"]
}

type Requests = Arc<Mutex<Vec<Value>>>;

/// The settings of the recording script, with its tokens in the secret store.
fn credentials(directory: &Path, case: &Value) -> (DeviceCredentials, Requests) {
    let secrets_dir = directory.join("secrets");
    let store = ServerSecretStore::open(&secrets_dir).unwrap();
    let encode = crate::auth_utils::base64_url_encode;
    for (prefix, id, field) in [
        ("device-host", "expo", "accessToken"),
        ("simlock-device-host", "pool", "agentToken"),
    ] {
        let name = format!("{prefix}-{}-{}", encode(id), encode(field));
        store.set(&name, b"saved-fixture").unwrap();
    }
    for (file, contents) in case["home"].as_object().into_iter().flatten() {
        let file = directory.join("home").join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, contents.as_str().unwrap()).unwrap();
    }
    let redacted = crate::server_settings::SECRET_REDACTED;
    let gateway = "https://pool.test:4700";
    let settings = json!({
        "easDeviceHosts": [
            { "id": "expo", "accessToken": redacted },
            { "id": "bare", "accessToken": "" },
            { "id": "vault", "accessToken": { "provider": "op", "reference": "op://a/b" } },
            { "id": "lost", "accessToken": redacted },
        ],
        "simlockDeviceHosts": [
            { "id": "pool", "gatewayUrl": format!("{gateway}/"), "agentToken": redacted },
            { "id": "bare", "gatewayUrl": gateway, "agentToken": "" },
        ],
    });
    let environment = case["env"].as_object().into_iter().flatten();
    let replies = case["http"].as_array().cloned().unwrap_or_default();
    let replies = Arc::new(Mutex::new(replies.into_iter()));
    let requests = Requests::default();
    let seen = Arc::clone(&requests);
    let http: HttpClientFn = Arc::new(move |request: HttpClientRequest| {
        let mut line = json!({ "method": request.method, "url": request.url });
        for name in ["authorization", "expo-session"] {
            if let Some(value) = request.headers.get(name) {
                line[name] = json!(value);
            }
        }
        seen.lock().unwrap().push(line);
        let reply = replies.lock().unwrap().next();
        Box::pin(async move {
            let reply = reply
                .ok_or_else(|| Arc::new(std::io::Error::other("connection refused")) as BoxError)?;
            Ok(HttpClientResponse {
                status: u16::try_from(reply["status"].as_u64().unwrap()).unwrap(),
                body: reply["body"].as_str().unwrap().as_bytes().to_vec(),
            })
        })
    });
    let credentials = DeviceCredentials {
        read_settings: Arc::new(move || Some(settings.clone())),
        secrets_dir,
        environment: environment
            .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned()))
            .collect(),
        home: directory.join("home").to_string_lossy().into_owned(),
        http,
    };
    (credentials, requests)
}

async fn answer(
    method: &str,
    credentials: &DeviceCredentials,
    payload: &Value,
) -> Result<Value, Failure> {
    if method == DEVICE_EAS_ACCOUNT {
        eas_account(credentials, payload).await
    } else {
        device_simlock_identity::identity(credentials, payload).await
    }
}

#[tokio::test]
async fn answers_every_recorded_case_like_node() {
    for method in [DEVICE_EAS_ACCOUNT, DEVICE_SIMLOCK_IDENTITY] {
        for (case, line) in golden_cases(method) {
            let name = format!("{method}: {}", case["name"]);
            let directory = tempfile::tempdir().unwrap();
            let (credentials, requests) = credentials(directory.path(), &case);
            let payload = &case["payload"];
            let is_valid = if method == DEVICE_EAS_ACCOUNT {
                is_valid_input(payload)
            } else {
                device_simlock_identity::is_valid_input(payload)
            };
            assert!(is_valid, "{name}");
            let exit = match answer(method, &credentials, payload).await {
                Ok(account) => json!({ "ok": account }),
                Err(Failure::Fail(error)) => json!({ "err": error }),
                Err(failure) => panic!("{name}: {failure:?}"),
            };
            assert_eq!(exit, line["exit"], "{name}");
            let expected = line.get("requests").cloned().unwrap_or_else(|| json!([]));
            assert_eq!(json!(*requests.lock().unwrap()), expected, "{name}");
        }
    }
}

#[tokio::test]
async fn node_answers_what_needs_its_secrets_or_did_not_reach_the_network() {
    let directory = tempfile::tempdir().unwrap();
    let (mut credentials, _) = credentials(directory.path(), &json!({}));
    let gateway = "https://pool.test:4700";
    for (method, payload) in [
        (
            DEVICE_EAS_ACCOUNT,
            json!({ "accessToken": "entered-fixture" }),
        ),
        (DEVICE_EAS_ACCOUNT, json!({ "hostId": "vault" })),
        (DEVICE_EAS_ACCOUNT, json!({ "hostId": "lost" })),
        (
            DEVICE_SIMLOCK_IDENTITY,
            json!({ "gatewayUrl": gateway, "agentToken": "entered-fixture" }),
        ),
    ] {
        let failure = answer(method, &credentials, &payload).await.unwrap_err();
        assert!(is_hand_back(failure), "{method} {payload}");
    }
    credentials.read_settings = Arc::new(|| None);
    let payload = json!({ "hostId": "expo" });
    let failure = eas_account(&credentials, &payload).await.unwrap_err();
    assert!(is_hand_back(failure));
}

#[test]
fn forwards_what_does_not_decode_to_itself() {
    let reference = json!({ "provider": "op", "reference": "op://a/b" });
    for payload in [
        json!(null),
        json!({ "hostId": "" }),
        json!({ "hostId": " a" }),
        json!({ "hostId": "a".repeat(129) }),
        json!({ "hostId": null }),
        json!({ "other": "a" }),
    ] {
        assert!(!is_valid_input(&payload), "{payload}");
        assert!(
            !device_simlock_identity::is_valid_input(&payload),
            "{payload}"
        );
    }
    assert!(!is_valid_input(&json!({ "accessToken": reference })));
    let payload = json!({ "agentToken": reference });
    assert!(!device_simlock_identity::is_valid_input(&payload));
    let payload = json!({ "gatewayUrl": "https://pool.test " });
    assert!(!device_simlock_identity::is_valid_input(&payload));
}
