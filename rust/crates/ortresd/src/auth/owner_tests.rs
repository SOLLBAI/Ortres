use std::net::{IpAddr, Ipv4Addr};

use axum::body::{Body, to_bytes};
use axum::http::Request;
use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::auth::environment_auth::EnvironmentAuth;

struct Home {
    folder: tempfile::TempDir,
    head: i64,
}

fn home() -> Home {
    let folder = tempfile::tempdir().unwrap();
    let connection = Connection::open(folder.path().join("statev2.sqlite")).unwrap();
    connection
        .execute_batch("PRAGMA journal_mode = WAL")
        .unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    let head = connection
        .query_row(
            "SELECT MAX(migration_id) FROM effect_sql_migrations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    Home { folder, head }
}

impl Home {
    fn path(&self, name: &str) -> String {
        self.folder.path().join(name).to_string_lossy().into_owned()
    }

    fn server(&self) -> Value {
        json!({
            "environmentId": "test-environment",
            "mode": "web",
            "host": null,
            "port": 3773,
            "baseDir": self.path(""),
            "stateDir": self.path(""),
            "logsDir": self.path("logs"),
            "secretsDir": self.path("secrets"),
            "settingsPath": self.path("settings.json"),
            "hostedAppUrl": "https://app.t3.codes",
            "agentApprovalAppUrl": "https://app.t3.codes",
        })
    }

    fn files(&self) -> Vec<String> {
        let entries = std::fs::read_dir(self.folder.path()).unwrap();
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with("statev2.sqlite-"))
            // SQLite keeps one beside the lock while it is held, on some systems.
            .filter(|name| *name != format!("{LOCK_FILE}-journal"))
            .collect();
        names.sort();
        names
    }

    /// Sign-in as Node opens it: the same files, without ortresd's lock.
    async fn as_node(&self) -> EnvironmentAuth {
        let connection = Connection::open(self.path("statev2.sqlite")).unwrap();
        let config = EnvironmentAuthLayerConfig {
            mode: "web".to_owned(),
            port: 3773,
            state_dir: self.path(""),
            environment_id: "test-environment".to_owned(),
            ..EnvironmentAuthLayerConfig::default()
        };
        let secrets = ServerSecretStore::open(self.path("secrets")).unwrap();
        environment_auth::layer(
            Arc::new(std::sync::Mutex::new(connection)),
            config,
            Arc::new(secrets),
            PolicyDocument::default(),
        )
        .await
        .unwrap()
    }
}

fn failing(_: Granted) -> BoxFuture<'static, Result<AuthRoutes, String>> {
    async { Err("no key".to_owned()) }.boxed()
}

fn who(owner: &AuthOwner) -> &'static str {
    match owner.answering() {
        Answering::Node => "node",
        Answering::Nobody => "nobody",
        Answering::Ortresd(_) => "ortresd",
    }
}

/// Exchanges a pairing code over HTTP. `None` when it was refused.
async fn sign_in(owner: &AuthOwner, credential: &str) -> Option<String> {
    let Answering::Ortresd(routes) = owner.answering() else {
        panic!("ortresd does not answer");
    };
    let body = format!(
        "grant_type=urn:ietf:params:oauth:grant-type:token-exchange&subject_token={credential}\
         &subject_token_type=urn:t3:params:oauth:token-type:environment-bootstrap\
         &requested_token_type=urn:ietf:params:oauth:token-type:access_token"
    );
    let request = Request::builder()
        .method("POST")
        .uri("/oauth/token")
        .header("host", "localhost:3773")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap();
    let (parts, body) = request.into_parts();
    let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let response = routes.serve(parts, body, peer).await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    body["access_token"].as_str().map(str::to_owned)
}

async fn is_signed_in(auth: &EnvironmentAuth, token: &str) -> bool {
    let request = json!({ "headers": { "authorization": format!("Bearer {token}") } });
    auth.authenticate_http_request(&request).await.is_ok()
}

#[tokio::test]
async fn node_and_ortresd_go_on_from_each_other() {
    let home = home();
    let node = home.as_node().await;
    let codes = [
        node.issue_startup_pairing_credential().await.unwrap(),
        node.issue_startup_pairing_credential().await.unwrap(),
    ];
    drop(node);

    let owner = AuthOwner::new(Some(open));
    alone(&owner, &home).await.unwrap();
    let token = sign_in(&owner, codes[0].credential.value()).await.unwrap();
    drop(owner);

    // No conversion, the session stands and the spent code stays spent.
    let node = home.as_node().await;
    assert!(is_signed_in(&node, &token).await);
    let spent = node
        .create_browser_session(codes[0].credential.value(), json!({}), None)
        .await;
    assert!(spent.is_err());
    drop(node);

    let owner = AuthOwner::new(Some(open));
    alone(&owner, &home).await.unwrap();
    assert_eq!(sign_in(&owner, codes[0].credential.value()).await, None);
    assert!(sign_in(&owner, codes[1].credential.value()).await.is_some());
}

async fn alone(owner: &AuthOwner, home: &Home) -> Result<Option<Arc<AuthRoutes>>, String> {
    let database = home.folder.path().join("statev2.sqlite");
    owner.own_alone(&database, home.head, home.server()).await
}

#[tokio::test]
async fn a_server_without_node_signs_its_first_administrator_in() {
    let home = home();
    let owner = AuthOwner::new(Some(open));
    let routes = alone(&owner, &home).await.unwrap().unwrap();
    assert_eq!(who(&owner), "ortresd");
    let link = routes
        .auth()
        .issue_startup_pairing_url("http://127.0.0.1:3773");
    let link = link.await.unwrap();
    let code = link.strip_prefix("http://127.0.0.1:3773/pair#token=");
    assert!(sign_in(&owner, code.unwrap()).await.is_some());
    assert_eq!(sign_in(&owner, code.unwrap()).await, None);
    assert!(matches!(
        AuthLock::take(home.folder.path()),
        Err(Refusal::Owned)
    ));
    // Never a second writer.
    assert!(alone(&owner, &home).await.is_err());
    assert_eq!(who(&owner), "ortresd");
}

const DEV_TOKEN: &str = "reusable-dev-auth-token-that-is-long-enough";

/// The server's sign-in where `mode` runs with `dev_url` and the reusable token.
async fn alone_with_dev_token(home: &Home, mode: &str, dev_url: Value) -> Arc<AuthRoutes> {
    let mut server = home.server();
    server["mode"] = json!(mode);
    server["devUrl"] = dev_url;
    server["devAuthToken"] = json!(DEV_TOKEN);
    server["devAllowedOrigins"] = json!(["https://allowed.example"]);
    let database = home.folder.path().join("statev2.sqlite");
    let owner = AuthOwner::new(Some(open));
    let routes = owner.own_alone(&database, home.head, server).await;
    routes.unwrap().unwrap()
}

#[tokio::test]
async fn a_development_server_takes_the_reusable_token_from_its_own_origins() {
    let home = home();
    let dev_url = json!("http://127.0.0.1:5173/");
    let routes = alone_with_dev_token(&home, "web", dev_url).await;
    let auth = routes.auth();
    let session = auth.create_browser_session(DEV_TOKEN, json!({}), None);
    let cookie = session.await.unwrap().cookie_name.unwrap();
    assert!(
        auth.create_browser_session("another", json!({}), None)
            .await
            .is_err()
    );
    for (origin, is_trusted) in [
        ("http://127.0.0.1:5173", true),
        ("https://allowed.example", true),
        ("http://127.0.0.1:5174", false),
        ("https://other.example", false),
    ] {
        let request = json!({
            "method": "GET",
            "url": "/",
            "headers": {
                "host": "127.0.0.1:3773",
                "origin": origin,
                "cookie": format!("{cookie}={DEV_TOKEN}"),
            },
        });
        let answer = auth.authenticate_http_request(&request).await;
        assert_eq!(answer.is_ok(), is_trusted, "{origin}");
    }
}

#[tokio::test]
async fn no_other_server_takes_the_reusable_token() {
    for (mode, dev_url) in [
        ("web", Value::Null),
        ("desktop", json!("http://127.0.0.1:5173/")),
    ] {
        let home = home();
        let routes = alone_with_dev_token(&home, mode, dev_url).await;
        let auth = routes.auth();
        let session = auth.create_browser_session(DEV_TOKEN, json!({}), None);
        assert!(session.await.is_err(), "{mode}");
        let bearer = json!({
            "method": "GET",
            "url": "/",
            "headers": { "authorization": format!("Bearer {DEV_TOKEN}") },
        });
        assert!(
            auth.authenticate_http_request(&bearer).await.is_err(),
            "{mode}"
        );
    }
}

#[tokio::test]
async fn a_server_without_node_opens_nothing_without_an_opener() {
    let home = home();
    let owner = AuthOwner::new(None);
    assert!(alone(&owner, &home).await.unwrap().is_none());
    assert_eq!(home.files(), ["statev2.sqlite"]);
}

#[tokio::test]
async fn a_server_without_node_waits_for_a_command() {
    let home = home();
    let command = Connection::open(home.path(LOCK_FILE)).unwrap();
    command
        .execute_batch("BEGIN; SELECT * FROM sqlite_schema;")
        .unwrap();
    let owner = AuthOwner::new(Some(open));
    let (opened, ()) = tokio::join!(alone(&owner, &home), async {
        tokio::time::sleep(LOCK_WAIT * 2).await;
        assert_eq!(who(&owner), "nobody");
        drop(command);
    });
    assert!(opened.unwrap().is_some());
}

#[tokio::test]
async fn a_server_without_node_has_nobody_after_a_failure() {
    let home = home();
    let mut incomplete = home.server();
    incomplete["environmentId"] = Value::Null;
    let owner = AuthOwner::new(Some(open));
    let database = home.folder.path().join("statev2.sqlite");
    let opened = owner.own_alone(&database, home.head, incomplete).await;
    assert!(opened.is_err());
    assert_eq!(who(&owner), "nobody");
    assert!(alone(&owner, &home).await.is_err());

    let other = AuthOwner::new(Some(failing));
    drop(owner);
    assert_eq!(alone(&other, &home).await.err().unwrap(), "no key");
    assert_eq!(who(&other), "nobody");
}

#[test]
fn leaves_every_other_path_to_node() {
    for path in [
        "/",
        "/ws",
        "/mcp",
        "/api/links/thread/item",
        "/api/projects",
    ] {
        assert!(matches!(answering(path), Answering::Node), "{path}");
    }
}
