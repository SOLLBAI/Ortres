use std::net::Ipv4Addr;
use std::time::Duration;

use axum::http::Request;
use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use pretty_assertions::assert_eq;

use super::super::environment_auth::renew_peer_link_session::EnvironmentAuthLayerConfig;
use super::super::session_store::{
    IssueSessionInput, IssueWebSocketTokenInput, IssuedSession, SessionStore,
};
use super::*;
use crate::auth_dpop::testkit::{DpopKey, SignInput};

const HOST: &str = "127.0.0.1:13773";
const SUBJECT: &str = "one-time-token";

/// A server's own files and services, as Node has them.
struct Fixture {
    config: ShadowConfig,
    connection: Arc<Mutex<Connection>>,
    secrets: Arc<ServerSecretStore>,
    sessions: SessionStore,
    dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("statev2.sqlite");
    let connection = Connection::open(&db_path).unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    let migration_head = connection
        .query_row(
            "SELECT MAX(migration_id) FROM effect_sql_migrations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    std::fs::write(dir.path().join("environment-id"), "environment-1\n").unwrap();
    let config = ShadowConfig {
        mode: "web".to_owned(),
        host: None,
        port: 13_773,
        state_dir: dir.path().to_str().unwrap().to_owned(),
        secrets_dir: dir.path().join("secrets"),
        db_path,
        migration_head,
    };
    let connection = Arc::new(Mutex::new(connection));
    let secrets = Arc::new(ServerSecretStore::open(&config.secrets_dir).unwrap());
    let sessions = session_store::layer(
        Arc::clone(&connection),
        SessionStoreConfig {
            mode: config.mode.clone(),
            port: config.port,
            state_dir: config.state_dir.clone(),
            environment_id: "environment-1".to_owned(),
            ..SessionStoreConfig::default()
        },
        &secrets,
    )
    .unwrap();
    Fixture {
        config,
        connection,
        secrets,
        sessions,
        dir,
    }
}

impl Fixture {
    async fn session(&self, proof_key: Option<&DpopKey>) -> IssuedSession {
        self.sessions
            .issue(IssueSessionInput {
                subject: Some(SUBJECT.to_owned()),
                method: Some("bearer-access-token".to_owned()),
                proof_key_thumbprint: proof_key.map(|key| key.thumbprint.clone()),
                ..IssueSessionInput::default()
            })
            .await
            .unwrap()
    }

    fn ticket(&self, session: &IssuedSession) -> String {
        self.sessions
            .issue_web_socket_token(
                &session.session_id,
                IssueWebSocketTokenInput {
                    ttl: Some(Duration::from_secs(60)),
                    audience: Some(AuthWebSocketTicketUse::Rpc),
                    proof_key_thumbprint: session.proof_key_thumbprint.clone(),
                },
            )
            .unwrap()
            .token
    }

    async fn check(&self, request: &Value, node: &NodeAnswer) -> Outcome {
        let now = now_ms();
        self.config.check(request, node, now, now).await
    }

    /// Every secret file and every row the check could have touched.
    fn state(&self) -> (Vec<String>, Vec<String>) {
        let mut files: Vec<String> = std::fs::read_dir(&self.config.secrets_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        let connection = self.connection.lock().unwrap();
        let mut rows = connection
            .prepare("SELECT * FROM auth_sessions ORDER BY session_id")
            .unwrap();
        let columns = rows.column_count();
        let rows = rows
            .query_map([], |row| {
                let values: Result<Vec<rusqlite::types::Value>, _> =
                    (0..columns).map(|column| row.get(column)).collect();
                Ok(format!("{:?}", values?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        (files, rows)
    }
}

fn parts(target: &str, authorization: Option<&str>) -> Parts {
    let mut request = Request::builder().uri(target).header("host", HOST);
    if let Some(authorization) = authorization {
        request = request.header("authorization", authorization);
    }
    request.body(()).unwrap().into_parts().0
}

fn read(parts: &Parts) -> Value {
    node_request(parts, Ipv4Addr::LOCALHOST.into(), false).unwrap()
}

fn bearer(token: &str) -> Value {
    read(&parts("/ws", Some(&format!("Bearer {token}"))))
}

fn with_ticket(ticket: &str, proof: Option<&str>) -> Value {
    let proof = proof
        .map(|proof| format!("&dpop={proof}"))
        .unwrap_or_default();
    read(&parts(&format!("/ws?wsTicket={ticket}{proof}"), None))
}

fn proof(key: &DpopKey, ticket: &str) -> String {
    key.sign(SignInput {
        method: "GET",
        url: &format!("http://{HOST}/ws"),
        token: ticket,
        iat: now_ms() / 1_000,
    })
}

fn frame(session: &IssuedSession) -> Value {
    json!({
        "_tag": "OrtresdSession",
        "sessionId": session.session_id,
        "scopes": session.scopes,
        "subject": SUBJECT,
        "expiresAt": format_iso_millis(session.expires_at_ms),
    })
}

fn accepted(session: &IssuedSession) -> NodeAnswer {
    NodeAnswer::Accepted(frame(session))
}

fn refused(reason: &str, dpop: Option<&str>) -> NodeAnswer {
    let body = json!({ "code": "auth_invalid", "reason": reason, "dpopFailureReason": dpop });
    NodeAnswer::refused(401, Some(body.to_string().as_bytes())).unwrap()
}

fn mismatched(kind: Mismatch) -> Outcome {
    Outcome::Mismatched(vec![kind])
}

#[test]
fn is_off_unless_the_variable_is_true() {
    for on in ["true", "yes", "on", "1", "y"] {
        assert!(is_enabled(Some(on)), "{on}");
    }
    for off in [None, Some(""), Some("0"), Some("false"), Some("maybe")] {
        assert!(!is_enabled(off), "{off:?}");
    }
}

#[test]
fn needs_a_server_that_says_it_is_not_in_development() {
    let listen = |facts: Value| {
        let line = json!({
            "host": null, "port": 3773, "privateNetworkOnly": false, "mtls": false,
            "homeDir": "/h", "stateDir": "/h/u", "secretsDir": "/h/u/secrets",
            "mtlsDir": "/h/u/mtls", "dbPath": "/h/u/statev2.sqlite", "migrationHead": 1,
            "gitCommand": null, "collationLocale": "en-US", "managedPolicy": false,
            "marketplaceLibraryDir": "/h/library", "marketplaceCatalog": null,
            "serverSelfUpdate": null, "serverFacts": facts,
        });
        Listen::parse(&format!("ORTRES_SIDECAR_LISTEN {line}")).unwrap()
    };
    let known = ShadowConfig::of(&listen(json!({ "mode": "web", "development": false })));
    assert_eq!(known.unwrap().mode, "web");
    let development = listen(json!({ "mode": "web", "development": true }));
    assert!(ShadowConfig::of(&development).is_none());
    let mut older = listen(json!({}));
    assert!(ShadowConfig::of(&older).is_none());
    older.server_facts = None;
    assert!(ShadowConfig::of(&older).is_none());
}

#[tokio::test]
async fn agrees_on_a_token_and_on_a_ticket() {
    let f = fixture();
    let session = f.session(None).await;
    let node = accepted(&session);
    assert_eq!(
        f.check(&bearer(&session.token), &node).await,
        Outcome::Agreed
    );
    let request = with_ticket(&f.ticket(&session), None);
    assert_eq!(f.check(&request, &node).await, Outcome::Agreed);
}

#[tokio::test]
async fn names_each_field_that_differs() {
    let f = fixture();
    let session = f.session(None).await;
    let request = bearer(&session.token);
    for (key, value, kind) in [
        ("sessionId", json!("another"), Mismatch::SessionId),
        ("subject", json!("another"), Mismatch::Subject),
        ("scopes", json!(["orchestration:read"]), Mismatch::Scopes),
        (
            "expiresAt",
            json!("2000-01-01T00:00:00.000Z"),
            Mismatch::Expiry,
        ),
    ] {
        let mut frame = frame(&session);
        frame[key] = value;
        let outcome = f.check(&request, &NodeAnswer::Accepted(frame)).await;
        assert_eq!(outcome, mismatched(kind));
    }
    let nothing_alike = json!({ "sessionId": "x", "subject": "x", "scopes": [], "expiresAt": "x" });
    let outcome = f
        .check(&request, &NodeAnswer::Accepted(nothing_alike))
        .await;
    assert_eq!(outcome.labels().len(), 4);
}

#[tokio::test]
async fn does_not_call_a_frame_without_every_field_agreed() {
    let f = fixture();
    let session = f.session(None).await;
    let frame = json!({ "sessionId": session.session_id, "scopes": session.scopes });
    let outcome = f
        .check(&bearer(&session.token), &NodeAnswer::Accepted(frame))
        .await;
    assert!(matches!(outcome, Outcome::Unchecked(_)), "{outcome:?}");
}

#[tokio::test]
async fn names_a_credential_only_one_side_takes() {
    let f = fixture();
    let session = f.session(None).await;
    let node = accepted(&session);
    assert_eq!(
        f.check(&bearer("not-a-token"), &node).await,
        mismatched(Mismatch::RefusedHere("MalformedSessionTokenError"))
    );
    assert_eq!(
        f.check(&read(&parts("/ws", None)), &node).await,
        mismatched(Mismatch::RefusedHere("missing_credential"))
    );
    assert_eq!(
        f.check(
            &bearer(&session.token),
            &refused("invalid_credential", None)
        )
        .await,
        mismatched(Mismatch::AcceptedHere)
    );
}

#[tokio::test]
async fn compares_the_reason_when_both_refuse() {
    let f = fixture();
    let request = bearer("not-a-token");
    assert_eq!(
        f.check(&request, &refused("invalid_credential", None))
            .await,
        Outcome::Agreed
    );
    assert_eq!(
        f.check(&request, &refused("missing_credential", None))
            .await,
        mismatched(Mismatch::RefusalReason("invalid_credential"))
    );
    let unread = NodeAnswer::refused(401, Some(b"{\"reas")).unwrap();
    assert_eq!(f.check(&request, &unread).await, Outcome::Agreed);
}

#[test]
fn takes_only_a_401_for_a_refused_credential() {
    for status in [400, 403, 426, 500] {
        assert!(
            NodeAnswer::refused(status, Some(b"{}")).is_none(),
            "{status}"
        );
    }
}

#[tokio::test]
async fn a_session_revoked_meanwhile_is_no_mismatch() {
    let f = fixture();
    let session = f.session(None).await;
    let ticket = with_ticket(&f.ticket(&session), None);
    let before = now_ms();
    assert!(f.sessions.revoke(&session.session_id).await.unwrap());
    let node = accepted(&session);
    for (request, tag) in [
        (bearer(&session.token), "SessionTokenRevokedError"),
        (ticket, "WebSocketSessionRevokedError"),
    ] {
        assert_eq!(
            f.config.check(&request, &node, before, now_ms()).await,
            Outcome::Unchecked("revoked meanwhile")
        );
        // Node let in a session that had been revoked before the upgrade came.
        let later = now_ms() + 1_000;
        assert_eq!(
            f.config.check(&request, &node, later, later).await,
            mismatched(Mismatch::RefusedHere(tag))
        );
    }
}

#[tokio::test]
async fn a_ticket_that_expires_meanwhile_is_no_mismatch() {
    let f = fixture();
    let session = f.session(None).await;
    let request = with_ticket(&f.ticket(&session), None);
    let began = now_ms();
    let ended = began + 120_000;
    for node in [accepted(&session), refused("invalid_credential", None)] {
        assert_eq!(
            f.config.check(&request, &node, began, ended).await,
            Outcome::Agreed
        );
    }
}

#[tokio::test]
async fn a_dpop_bound_ticket_is_not_spent() {
    let f = fixture();
    let key = DpopKey::make();
    let session = f.session(Some(&key)).await;
    let ticket = f.ticket(&session);
    let request = with_ticket(&ticket, Some(&proof(&key, &ticket)));
    let node = accepted(&session);
    let before = f.state();
    for _ in 0..2 {
        assert_eq!(f.check(&request, &node).await, Outcome::Agreed);
    }
    assert_eq!(f.state(), before);

    // The server's own service can still spend it, once.
    let auth = environment_auth::layer(
        Arc::clone(&f.connection),
        EnvironmentAuthLayerConfig {
            mode: f.config.mode.clone(),
            port: f.config.port,
            state_dir: f.config.state_dir.clone(),
            environment_id: "environment-1".to_owned(),
            ..EnvironmentAuthLayerConfig::default()
        },
        Arc::clone(&f.secrets),
        PolicyDocument::default(),
    )
    .await
    .unwrap();
    let spend = || auth.authenticate_web_socket_upgrade(&request, AuthWebSocketTicketUse::Rpc);
    assert_eq!(spend().await.unwrap().session_id, session.session_id);
    assert!(spend().await.is_err());
    assert_ne!(f.state().0, before.0);
}

#[tokio::test]
async fn leaves_a_replayed_proof_to_node() {
    let f = fixture();
    let key = DpopKey::make();
    let session = f.session(Some(&key)).await;
    let ticket = f.ticket(&session);
    let request = with_ticket(&ticket, Some(&proof(&key, &ticket)));
    let unread = NodeAnswer::refused(401, None).unwrap();
    for node in [refused("invalid_credential", Some("replay")), unread] {
        assert_eq!(
            f.check(&request, &node).await,
            Outcome::Unchecked("replayed proof")
        );
    }
    assert_eq!(
        f.check(
            &request,
            &refused("invalid_credential", Some("key_mismatch"))
        )
        .await,
        mismatched(Mismatch::AcceptedHere)
    );
    let without_proof = with_ticket(&ticket, None);
    assert_eq!(
        f.check(&without_proof, &accepted(&session)).await,
        mismatched(Mismatch::RefusedHere("invalid_proof"))
    );
}

#[tokio::test]
async fn creates_no_signing_key() {
    let mut f = fixture();
    let session = f.session(None).await;
    f.config.secrets_dir = f.dir.path().join("elsewhere");
    assert_eq!(
        f.check(&bearer(&session.token), &accepted(&session)).await,
        Outcome::Unchecked("no signing key")
    );
    assert!(!f.config.secrets_dir.exists());
}

#[tokio::test]
async fn counts_what_it_saw_and_drops_checks_beyond_its_limit() {
    let f = fixture();
    let session = f.session(None).await;
    let shadow = Arc::new(UpgradeShadow::new(f.config.clone()));
    let parts = parts("/ws", Some(&format!("Bearer {}", session.token)));
    let watch = || WatchedUpgrade::new(Arc::clone(&shadow), &parts, Ipv4Addr::LOCALHOST.into());
    watch().finish(accepted(&session)).unwrap().await.unwrap();
    let all = u32::try_from(MAX_CHECKS).unwrap();
    let busy = shadow.permits.try_acquire_many(all).unwrap();
    assert!(watch().finish(accepted(&session)).is_none());
    drop(busy);
    let seen = shadow.seen.lock().unwrap().clone();
    let expected = [
        ("agreed".to_owned(), 1),
        ("not checked: busy".to_owned(), 1),
    ];
    assert_eq!(seen, BTreeMap::from(expected));
}

#[tokio::test]
async fn a_request_that_is_refused_unread_agrees_only_with_a_refusal() {
    let f = fixture();
    let session = f.session(None).await;
    let shadow = Arc::new(UpgradeShadow::new(f.config.clone()));
    let mut parts = parts("/ws", Some("Bearer a"));
    let second = "Bearer b".parse().unwrap();
    parts.headers.append("authorization", second);
    for node in [accepted(&session), refused("invalid_credential", None)] {
        WatchedUpgrade::new(Arc::clone(&shadow), &parts, Ipv4Addr::LOCALHOST.into())
            .finish(node)
            .unwrap()
            .await
            .unwrap();
    }
    let seen = shadow.seen.lock().unwrap().clone();
    let labels: Vec<&str> = seen.keys().map(String::as_str).collect();
    assert_eq!(
        labels,
        ["agreed", "mismatch: Node accepted, refused here (request)"]
    );
}
