use std::net::Ipv4Addr;
use std::sync::Mutex;

use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use pretty_assertions::assert_eq;
use rusqlite::Connection;

use super::*;
use crate::auth::environment_auth::layer;
use crate::auth::environment_auth::renew_peer_link_session::EnvironmentAuthLayerConfig;
use crate::policy::managed_limits::PolicyDocument;

const HOST: &str = "127.0.0.1:4321";

struct Server {
    folder: tempfile::TempDir,
    channel: CliChannel,
    auth: EnvironmentAuth,
    files: Arc<ServerSecretStore>,
}

/// A server whose channel is not open yet.
async fn server() -> Server {
    let folder = tempfile::tempdir().unwrap();
    let connection = Connection::open_in_memory().unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    let files = Arc::new(ServerSecretStore::open(folder.path().join("secrets")).unwrap());
    let config = EnvironmentAuthLayerConfig {
        mode: "web".to_owned(),
        port: 3773,
        state_dir: folder.path().to_string_lossy().into_owned(),
        environment_id: "test-environment".to_owned(),
        ..EnvironmentAuthLayerConfig::default()
    };
    let auth = layer(
        Arc::new(Mutex::new(connection)),
        config,
        Arc::clone(&files),
        PolicyDocument::default(),
    )
    .await
    .unwrap();
    let channel = CliChannel::default();
    channel
        .address
        .set(SocketAddr::from((Ipv4Addr::LOCALHOST, 4321)))
        .unwrap();
    Server {
        folder,
        channel,
        auth,
        files,
    }
}

async fn open_server() -> Server {
    let server = server().await;
    server.open();
    server
}

impl Server {
    fn open(&self) {
        let files = Arc::clone(&self.files);
        self.channel.open(self.auth.clone(), files).unwrap();
    }

    fn file(&self) -> Option<Value> {
        let contents = self.files.get(FILE).unwrap()?;
        Some(serde_json::from_slice(&contents).unwrap())
    }

    fn secret(&self) -> String {
        let file = self.file().unwrap();
        file["secret"].as_str().unwrap().to_owned()
    }

    async fn send(&self, headers: &[(&str, &str)], body: &str) -> (u16, Value) {
        let mut request = Request::builder().method("POST").uri(PATH);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let request = request.body(Body::from(body.to_owned())).unwrap();
        let response = self.channel.answer(request).await;
        let status = response.status().as_u16();
        let headers = response.headers();
        assert_eq!(headers.get("cache-control").unwrap(), "no-store");
        assert!(!headers.contains_key("access-control-allow-origin"));
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    async fn call(&self, call: &str, input: Value) -> (u16, Value) {
        let secret = self.secret();
        let mut body = json!({ "call": call });
        if !input.is_null() {
            body["input"] = input;
        }
        let headers = [("host", HOST), (SECRET_HEADER, secret.as_str())];
        self.send(&headers, &body.to_string()).await
    }

    async fn value(&self, call: &str, input: Value) -> Value {
        let (status, body) = self.call(call, input).await;
        assert_eq!(status, 200, "{call}: {body}");
        body["value"].clone()
    }

    async fn is_signed_in(&self, token: &Value) -> bool {
        let bearer = format!("Bearer {}", token.as_str().unwrap());
        let request = json!({ "headers": { "authorization": bearer } });
        self.auth.authenticate_http_request(&request).await.is_ok()
    }
}

const LIST: &str = r#"{"call":"listSessions"}"#;

#[tokio::test]
async fn refuses_a_browser_and_a_proxy_even_with_the_secret() {
    let server = open_server().await;
    let secret = server.secret();
    for (name, value) in [
        ("origin", "http://127.0.0.1:4321"),
        ("origin", "null"),
        ("cookie", "a=b"),
        ("sec-fetch-site", "same-origin"),
        ("forwarded", "for=192.0.2.1"),
        ("via", "1.1 proxy"),
        ("x-forwarded-for", "127.0.0.1"),
        ("x-forwarded-host", HOST),
        (SIDECAR_HEADER, "guess"),
    ] {
        let headers = [
            ("host", HOST),
            (SECRET_HEADER, secret.as_str()),
            (name, value),
        ];
        assert_eq!(server.send(&headers, LIST).await.0, 403, "{name}");
    }
}

#[tokio::test]
async fn refuses_another_host_name() {
    let server = open_server().await;
    let secret = server.secret();
    for host in ["localhost:4321", "rebound.example:4321", "127.0.0.1", ""] {
        let headers = [("host", host), (SECRET_HEADER, secret.as_str())];
        assert_eq!(server.send(&headers, LIST).await.0, 403, "{host}");
    }
    assert_eq!(
        server
            .send(&[(SECRET_HEADER, secret.as_str())], LIST)
            .await
            .0,
        403
    );
}

#[tokio::test]
async fn refuses_a_wrong_secret() {
    let server = open_server().await;
    let secret = server.secret();
    let shorter = secret.get(1..).unwrap();
    let longer = format!("{secret}0");
    let zeros = "0".repeat(secret.len());
    for wrong in ["", shorter, &longer, &zeros] {
        let headers = [("host", HOST), (SECRET_HEADER, wrong)];
        assert_eq!(server.send(&headers, LIST).await, (401, Value::Null));
    }
    assert_eq!(server.send(&[("host", HOST)], LIST).await.0, 401);
    let headers = [("host", HOST), (SECRET_HEADER, secret.as_str())];
    assert_eq!(server.send(&headers, LIST).await.0, 200);
}

#[tokio::test]
async fn the_file_lasts_as_long_as_the_run() {
    let server = server().await;
    let headers = [("host", HOST), (SECRET_HEADER, "")];
    // Left behind by a run that was killed.
    let stale = json!({ "version": 1, "pid": 1, "port": 1, "secret": "old" });
    let bytes = stale.to_string();
    server.files.create(FILE, bytes.as_bytes()).unwrap();
    assert_eq!(server.send(&headers, LIST).await.0, 503);

    server.open();
    let file = server.file().unwrap();
    assert_eq!(file["version"], json!(1));
    assert_eq!(file["pid"], json!(std::process::id()));
    assert_eq!(file["port"], json!(4321));
    let first = server.secret();
    assert_eq!(first.len(), 64);
    let old = [("host", HOST), (SECRET_HEADER, "old")];
    assert_eq!(server.send(&old, LIST).await.0, 401);

    server.channel.close();
    assert_eq!(server.file(), None);
    let closed = [("host", HOST), (SECRET_HEADER, first.as_str())];
    assert_eq!(server.send(&closed, LIST).await.0, 503);
    server.channel.close();

    server.open();
    assert_ne!(server.secret(), first);
    assert_eq!(server.send(&closed, LIST).await.0, 401);
}

#[cfg(unix)]
#[tokio::test]
async fn only_the_owner_can_read_the_file() {
    use std::os::unix::fs::PermissionsExt as _;

    let server = open_server().await;
    let secrets = server.folder.path().join("secrets");
    let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode(&secrets.join(format!("{FILE}.bin"))) & 0o777, 0o600);
    assert_eq!(mode(&secrets) & 0o777, 0o700);
}

#[tokio::test]
async fn opens_nothing_without_the_internal_listener() {
    let server = server().await;
    let files = Arc::clone(&server.files);
    let opened = CliChannel::default().open(server.auth.clone(), files);
    assert!(opened.is_err());
    assert_eq!(server.file(), None);
    assert!(server.folder.path().exists());
}

#[tokio::test]
async fn refuses_what_is_no_call_of_a_command() {
    let server = open_server().await;
    for (call, input) in [
        ("issueConnectCredential", json!({})),
        ("revokePairingLink", json!({})),
        ("issueSession", json!({ "scopes": [] })),
        ("issueSession", json!({ "scopes": ["everything"] })),
        (
            "createPairingLink",
            json!({ "scopes": ["access:read"], "ttlMs": -1 }),
        ),
        (
            "createPairingLink",
            json!({ "scopes": ["access:read"], "ttlMs": u64::MAX }),
        ),
    ] {
        let answer = server.call(call, input).await;
        assert_eq!(answer, (400, Value::Null), "{call}");
    }
    let secret = server.secret();
    let headers = [("host", HOST), (SECRET_HEADER, secret.as_str())];
    let large = format!("{LIST}{}", " ".repeat(MAX_BODY_BYTES));
    assert_eq!(server.send(&headers, &large).await.0, 400);
    assert_eq!(server.value("listSessions", Value::Null).await, json!([]));
}

#[tokio::test]
async fn creates_lists_and_revokes_pairing_links() {
    let server = open_server().await;
    let input = json!({ "scopes": ["orchestration:read"], "label": "Phone", "ttlMs": 60_000 });
    let issued = server.value("createPairingLink", input).await;
    assert_eq!(issued["scopes"], json!(["orchestration:read"]));
    assert_eq!(issued["subject"], json!("one-time-token"));
    assert_eq!(issued["label"], json!("Phone"));
    let credential = issued["credential"].as_str().unwrap();

    let links = server.value("listPairingLinks", json!({})).await;
    assert_eq!(links[0]["id"], issued["id"]);
    assert_eq!(links[0]["expiresAt"], issued["expiresAt"]);
    assert!(!links.to_string().contains(credential));
    let without = json!({ "excludeSubjects": ["one-time-token"] });
    assert_eq!(server.value("listPairingLinks", without).await, json!([]));

    let id = json!({ "id": issued["id"] });
    let revoked = server.value("revokePairingLink", id.clone()).await;
    assert_eq!(revoked, json!(true));
    assert_eq!(server.value("revokePairingLink", id).await, json!(false));
}

#[tokio::test]
async fn issues_lists_and_revokes_sessions() {
    let server = open_server().await;
    let input = json!({ "scopes": ["access:write"], "subject": "cli", "label": "t3 cli" });
    let issued = server.value("issueSession", input).await;
    assert_eq!(issued["method"], json!("bearer-access-token"));
    assert_eq!(
        issued["client"],
        json!({ "label": "t3 cli", "deviceType": "bot" })
    );
    assert!(server.is_signed_in(&issued["token"]).await);
    let sessions = server.value("listSessions", Value::Null).await;
    assert_eq!(sessions[0]["sessionId"], issued["sessionId"]);
    let id = json!({ "sessionId": issued["sessionId"] });
    assert_eq!(server.value("revokeSession", id.clone()).await, json!(true));
    assert!(!server.is_signed_in(&issued["token"]).await);
    assert_eq!(server.value("revokeClient", id).await, json!(false));

    let agent = json!({ "label": "t3 thread cli" });
    let agent = server.value("issueMcpClientSession", agent).await;
    let id = json!({ "sessionId": agent["sessionId"] });
    assert_eq!(server.value("revokeClient", id).await, json!(true));
}

#[tokio::test]
async fn answers_for_connect_devices() {
    let server = open_server().await;
    let devices = server.value("listConnectDevices", Value::Null).await;
    assert_eq!(devices, json!([]));
    let code = json!({ "verificationCode": "K7QM-2XFD" });
    for call in ["connectRequestsShowingCode", "connectDevicesShowingCode"] {
        assert_eq!(server.value(call, code.clone()).await, json!([]));
    }
    let request = json!({ "pairingLinkId": "none" });
    let approved = server.value("approveConnectDevice", request).await;
    assert_eq!(approved, json!(false));
    let key = json!({ "proofKeyThumbprint": "none" });
    let revoked = server.value("revokeConnectDevice", key).await;
    assert_eq!(revoked, json!(false));
}
