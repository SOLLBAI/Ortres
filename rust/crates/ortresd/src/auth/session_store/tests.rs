use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use jiff::Timestamp;
use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::json;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::web_socket_token_issue_error::{
    ClaimsEncodingOperation, ProofKeySessionsOperation, lock, system_deps,
};
use super::*;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::auth_utils::{base64_url_decode_utf8, base64_url_encode};
use crate::payload_signer;
use crate::peer::peer_mcp_client::Sleep;

const SECOND: i64 = 1_000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
const START: i64 = 1_767_225_600_000;
const RELAY_KEY: &str = "relay-proof-key";

fn duration(ms: i64) -> Duration {
    Duration::from_millis(u64::try_from(ms).unwrap())
}

/// Fails a test whose event never comes.
async fn soon<T>(what: &str, event: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), event)
        .await
        .unwrap_or_else(|_| panic!("{what} never happened"))
}

/// `TestClock`: time moves only when the test moves it, and the sleeps on it can be watched.
#[derive(Clone)]
struct TestClock {
    now: Arc<watch::Sender<i64>>,
    deadlines: Arc<watch::Sender<Vec<i64>>>,
    sleeps: Arc<watch::Sender<usize>>,
}

struct Sleeping {
    deadline: i64,
    deadlines: Arc<watch::Sender<Vec<i64>>>,
}

impl Drop for Sleeping {
    fn drop(&mut self) {
        self.deadlines.send_modify(|deadlines| {
            let index = deadlines.iter().position(|at| *at == self.deadline);
            deadlines.swap_remove(index.unwrap());
        });
    }
}

impl TestClock {
    fn new() -> Self {
        Self {
            now: Arc::new(watch::Sender::new(START)),
            deadlines: Arc::default(),
            sleeps: Arc::default(),
        }
    }

    fn now(&self) -> i64 {
        *self.now.borrow()
    }

    fn set(&self, ms: i64) {
        self.now.send_replace(ms);
    }

    fn advance(&self, ms: i64) {
        self.set(self.now() + ms);
    }

    fn sleep(&self) -> Sleep {
        let clock = self.clone();
        Arc::new(move |duration| {
            let deadline = clock.now() + i64::try_from(duration.as_millis()).unwrap();
            clock.deadlines.send_modify(|all| all.push(deadline));
            clock.sleeps.send_modify(|count| *count += 1);
            let sleeping = Sleeping {
                deadline,
                deadlines: Arc::clone(&clock.deadlines),
            };
            let mut now = clock.now.subscribe();
            Box::pin(async move {
                let _sleeping = sleeping;
                now.wait_for(|now| *now >= deadline).await.unwrap();
            })
        })
    }
}

struct Fixture {
    store: SessionStore,
    clock: TestClock,
    connection: Arc<Mutex<Connection>>,
    secrets: ServerSecretStore,
    _dir: tempfile::TempDir,
}

fn migrate(connection: &Connection) {
    run_migrations(
        connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
}

fn config() -> SessionStoreConfig {
    SessionStoreConfig {
        mode: "web".to_owned(),
        state_dir: "/tmp/t3-auth-session-test/userdata".to_owned(),
        environment_id: "test-environment".to_owned(),
        ..SessionStoreConfig::default()
    }
}

fn fixture_with(sleep: impl FnOnce(&TestClock) -> Sleep) -> Fixture {
    let connection = Connection::open_in_memory().unwrap();
    migrate(&connection);
    let connection = Arc::new(Mutex::new(connection));
    let dir = tempfile::tempdir().unwrap();
    let secrets = ServerSecretStore::open(dir.path().join("secrets")).unwrap();
    let clock = TestClock::new();
    let now = clock.clone();
    let deps = SessionStoreDeps {
        now: Arc::new(move || Timestamp::from_millisecond(now.now()).unwrap()),
        sleep: sleep(&clock),
        ..system_deps(Arc::clone(&connection), config())
    };
    Fixture {
        store: make(deps, &secrets).unwrap(),
        clock,
        connection,
        secrets,
        _dir: dir,
    }
}

fn fixture() -> Fixture {
    fixture_with(TestClock::sleep)
}

impl Fixture {
    fn execute(&self, sql: &str) {
        lock(&self.connection).execute_batch(sql).unwrap();
    }

    fn sign(&self, claims: &str) -> String {
        let key = self
            .secrets
            .get_or_create_random("server-signing-key", 32)
            .unwrap();
        let payload = base64_url_encode(claims);
        let Ok(signature) = payload_signer::from_secret(&key).unwrap().sign(&payload);
        format!("{payload}.{signature}")
    }

    async fn issue(&self, input: IssueSessionInput) -> IssuedSession {
        self.store.issue(input).await.unwrap()
    }

    async fn listed(&self) -> Vec<AuthClientSession> {
        self.store.list_active().await.unwrap()
    }

    async fn listed_ids(&self) -> Vec<String> {
        let mut ids: Vec<_> = self
            .listed()
            .await
            .into_iter()
            .map(|session| session.session_id)
            .collect();
        ids.sort();
        ids
    }

    /// A live socket's watch, once it waits for its first deadline.
    async fn watch(&self, session_id: &str, proof_key_thumbprint: Option<&str>) -> Watcher {
        let mut sleeps = self.clock.sleeps.subscribe();
        let before = *sleeps.borrow();
        let store = self.store.clone();
        let session_id = session_id.to_owned();
        let key = proof_key_thumbprint.map(str::to_owned);
        let task = tokio::spawn(async move {
            store
                .await_invalidation(&session_id, key.as_deref())
                .await
                .unwrap();
        });
        soon("the first wait", sleeps.wait_for(|sleeps| *sleeps > before))
            .await
            .unwrap();
        Watcher {
            task,
            clock: self.clock.clone(),
        }
    }
}

struct Watcher {
    task: JoinHandle<()>,
    clock: TestClock,
}

impl Watcher {
    async fn closed(self) {
        soon("the invalidation", self.task).await.unwrap();
    }

    /// The watch has looked at the current time and waits for a later one.
    async fn assert_open(&mut self) {
        let mut deadlines = self.clock.deadlines.subscribe();
        let now = self.clock.now();
        tokio::select! {
            waiting = soon("the next wait", deadlines.wait_for(|all| all.iter().any(|at| *at > now))) => {
                waiting.unwrap();
            }
            _ = &mut self.task => panic!("the socket closed early"),
        }
    }

    /// The watch has woken and gone back to waiting since `sleeps` were counted.
    async fn assert_open_after(&mut self, sleeps: usize) {
        let mut count = self.clock.sleeps.subscribe();
        tokio::select! {
            waiting = soon("the next wait", count.wait_for(|count| *count > sleeps)) => {
                waiting.unwrap();
            }
            _ = &mut self.task => panic!("the socket closed early"),
        }
    }
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn subject(subject: &str) -> IssueSessionInput {
    IssueSessionInput {
        subject: Some(subject.to_owned()),
        ..IssueSessionInput::default()
    }
}

fn relay_session_input() -> IssueSessionInput {
    IssueSessionInput {
        subject: Some("managed-relay-bootstrap".to_owned()),
        method: Some("dpop-access-token".to_owned()),
        proof_key_thumbprint: Some(RELAY_KEY.to_owned()),
        ttl: Some(duration(HOUR)),
        client: Some(json!({ "label": "Relay desktop", "deviceType": "desktop" })),
        ..IssueSessionInput::default()
    }
}

fn renewal<P>(consume_proof: P) -> RenewSessionInput<P> {
    RenewSessionInput {
        proof_key_thumbprint: RELAY_KEY.to_owned(),
        ttl: duration(HOUR),
        renewal_window: duration(2 * HOUR),
        consume_proof,
    }
}

fn renewable_input() -> IssueSessionInput {
    IssueSessionInput {
        renewal_window: Some(duration(2 * HOUR)),
        ..relay_session_input()
    }
}

async fn proof_accepted() -> Result<(), String> {
    Ok(())
}

fn refusal<E: fmt::Debug>(error: RenewSessionError<E>) -> SessionCredentialInvalidError {
    match error {
        RenewSessionError::Credential(SessionCredentialError::Invalid(error)) => error,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

async fn next(
    changes: &mut BoxStream<'static, SessionCredentialChange>,
) -> SessionCredentialChange {
    soon("the next change", changes.next()).await.unwrap()
}

async fn next_upsert(
    changes: &mut BoxStream<'static, SessionCredentialChange>,
) -> AuthClientSession {
    match next(changes).await {
        SessionCredentialChange::ClientUpserted { client_session } => client_session,
        other => panic!("expected an upsert, got {other:?}"),
    }
}

async fn next_removed(changes: &mut BoxStream<'static, SessionCredentialChange>) -> String {
    match next(changes).await {
        SessionCredentialChange::ClientRemoved { session_id } => session_id,
        other => panic!("expected a removal, got {other:?}"),
    }
}

const REJECT_INSERT: &str = "
    CREATE TRIGGER reject_auth_session_insert BEFORE INSERT ON auth_sessions
    BEGIN
      SELECT RAISE(ABORT, 'simulated insert failure');
    END";
const REJECT_REVOCATION: &str = "
    CREATE TRIGGER reject_auth_session_revocation BEFORE UPDATE OF revoked_at ON auth_sessions
    BEGIN
      SELECT RAISE(ABORT, 'simulated revocation failure');
    END";

/// A server's store on its own directory, opened as at startup.
fn disk_store(base_dir: &Path, token: Option<&str>) -> SessionStore {
    let connection = Connection::open(base_dir.join("statev2.sqlite")).unwrap();
    migrate(&connection);
    layer(
        Arc::new(Mutex::new(connection)),
        SessionStoreConfig {
            state_dir: base_dir.display().to_string(),
            environment_id: base_dir.display().to_string(),
            dev_url: Some("http://127.0.0.1:5173".to_owned()),
            dev_auth_token: token.map(str::to_owned),
            ..config()
        },
        &ServerSecretStore::open(base_dir.join("secrets")).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn invalidates_every_connection_for_a_session_and_leaves_other_sessions_active() {
    for operation in ["revoke", "revokeAllExcept", "replace"] {
        let test = fixture();
        let owner = test.issue(subject("owner")).await;
        let client = test.issue(relay_session_input()).await;
        let mut owner_watcher = test.watch(&owner.session_id, None).await;
        let first = test.watch(&client.session_id, Some(RELAY_KEY)).await;
        let second = test.watch(&client.session_id, Some(RELAY_KEY)).await;
        match operation {
            "revoke" => assert!(test.store.revoke(&client.session_id).await.unwrap()),
            "revokeAllExcept" => assert_eq!(
                test.store
                    .revoke_all_except(&owner.session_id)
                    .await
                    .unwrap(),
                1
            ),
            _ => {
                test.issue(IssueSessionInput {
                    replace_session_id: Some(client.session_id.clone()),
                    ..relay_session_input()
                })
                .await;
            }
        }
        first.closed().await;
        second.closed().await;
        owner_watcher.assert_open().await;
        soon(
            operation,
            test.store.await_invalidation(&client.session_id, None),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn expires_a_connected_session_at_its_credential_deadline() {
    let test = fixture();
    let client = test.issue(relay_session_input()).await;
    test.store.mark_connected(&client.session_id).await;
    let mut watcher = test.watch(&client.session_id, Some(RELAY_KEY)).await;
    test.clock.advance(HOUR - 1);
    watcher.assert_open().await;
    test.clock.advance(1);
    watcher.closed().await;
    soon(
        "an expired session",
        test.store.await_invalidation(&client.session_id, None),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn closes_a_dpop_socket_at_its_minute_after_a_renewal() {
    struct Case {
        name: &'static str,
        renewal: IssueSessionInput,
        closes_at_minute: i64,
        media_ticket: bool,
        revoke: Option<&'static str>,
    }
    let case = |name, renewal, closes_at_minute| Case {
        name,
        renewal,
        closes_at_minute,
        media_ticket: false,
        revoke: None,
    };
    let cases = [
        case("a renewal for the same key", relay_session_input(), 119),
        Case {
            media_ticket: true,
            ..case(
                "a renewal for the same key, on a media ticket",
                relay_session_input(),
                119,
            )
        },
        case(
            "a renewal for another key",
            IssueSessionInput {
                proof_key_thumbprint: Some("other-proof-key".to_owned()),
                ..relay_session_input()
            },
            60,
        ),
        case(
            "a renewal with fewer scopes",
            IssueSessionInput {
                scopes: Some(owned(&["orchestration:read"])),
                ..relay_session_input()
            },
            60,
        ),
        Case {
            revoke: Some("original"),
            ..case(
                "a renewal, until the original is revoked",
                relay_session_input(),
                90,
            )
        },
        Case {
            revoke: Some("renewal"),
            ..case(
                "a renewal, until the renewal is revoked",
                relay_session_input(),
                90,
            )
        },
    ];
    for case in cases {
        println!(
            "closes at minute {} after {}",
            case.closes_at_minute, case.name
        );
        let test = fixture();
        let client = test.issue(relay_session_input()).await;
        // Media tickets carry no proof key, so their routes wait without one.
        let (session_id, key) = if case.media_ticket {
            let ticket = test
                .store
                .issue_web_socket_token(
                    &client.session_id,
                    IssueWebSocketTokenInput {
                        audience: Some(AuthWebSocketTicketUse::Media),
                        ..IssueWebSocketTokenInput::default()
                    },
                )
                .unwrap();
            let ticket = test
                .store
                .verify_web_socket_token(&ticket.token)
                .await
                .unwrap();
            assert_eq!(ticket.audience, Some(AuthWebSocketTicketUse::Media));
            (
                ticket.session.session_id,
                ticket.session.proof_key_thumbprint,
            )
        } else {
            (client.session_id.clone(), Some(RELAY_KEY.to_owned()))
        };
        let mut watcher = test.watch(&session_id, key.as_deref()).await;
        test.clock.advance(59 * MINUTE);
        let renewal = test.issue(case.renewal).await;
        test.clock
            .advance((case.closes_at_minute - 59) * MINUTE - 1);
        watcher.assert_open().await;
        test.clock.advance(1);
        match case.revoke {
            Some("original") => assert!(test.store.revoke(&client.session_id).await.unwrap()),
            Some(_) => assert!(test.store.revoke(&renewal.session_id).await.unwrap()),
            None => {}
        }
        watcher.closed().await;
    }
}

#[tokio::test]
async fn keeps_a_socket_on_a_session_renewed_in_place_until_its_moved_deadline() {
    let test = fixture();
    let client = test.issue(renewable_input()).await;
    let mut watcher = test.watch(&client.session_id, Some(RELAY_KEY)).await;
    test.clock.advance(90 * MINUTE);
    test.store
        .renew(&client.token, renewal(proof_accepted()))
        .await
        .unwrap();
    test.clock.advance(120 * MINUTE - 1);
    watcher.assert_open().await;
    test.clock.advance(1);
    watcher.closed().await;
}

#[tokio::test]
async fn closes_a_dpop_socket_when_an_earlier_renewal_in_its_chain_is_revoked() {
    let test = fixture();
    let client = test.issue(relay_session_input()).await;
    let mut watcher = test.watch(&client.session_id, Some(RELAY_KEY)).await;
    test.clock.advance(59 * MINUTE);
    let first = test.issue(relay_session_input()).await;
    test.clock.advance(MINUTE);
    watcher.assert_open().await;
    test.clock.advance(58 * MINUTE);
    test.issue(relay_session_input()).await;
    // Past the first renewal's expiry, so the socket now follows the second.
    test.clock.advance(2 * MINUTE);
    watcher.assert_open().await;
    assert!(test.store.revoke(&first.session_id).await.unwrap());
    watcher.closed().await;
}

#[tokio::test]
async fn keeps_a_renewed_dpop_socket_when_another_socket_on_its_expired_session_closes() {
    let test = fixture();
    let client = test.issue(relay_session_input()).await;
    test.store.mark_connected(&client.session_id).await;
    let mut watcher = test.watch(&client.session_id, Some(RELAY_KEY)).await;
    test.clock.advance(59 * MINUTE);
    test.issue(relay_session_input()).await;
    test.clock.advance(2 * MINUTE);
    watcher.assert_open().await;
    // An expired session that loses its last socket is reported as removed, not revoked.
    let sleeps = *test.clock.sleeps.borrow();
    let mut changes = test.store.stream_changes();
    test.store.mark_disconnected(&client.session_id).await;
    assert_eq!(next_removed(&mut changes).await, client.session_id);
    watcher.assert_open_after(sleeps).await;
    test.clock.advance(58 * MINUTE - 1);
    watcher.assert_open().await;
    test.clock.advance(1);
    watcher.closed().await;
}

#[tokio::test]
async fn keys_remote_cookies_by_environment_identity_instead_of_state_directory() {
    let dir = tempfile::tempdir().unwrap();
    let cookie_name = |state_dir: &str, environment_id: &str| {
        let connection = Connection::open_in_memory().unwrap();
        migrate(&connection);
        let store = layer(
            Arc::new(Mutex::new(connection)),
            SessionStoreConfig {
                host: Some("192.168.1.50".to_owned()),
                state_dir: state_dir.to_owned(),
                environment_id: environment_id.to_owned(),
                ..config()
            },
            &ServerSecretStore::open(dir.path()).unwrap(),
        )
        .unwrap();
        assert_eq!(store.legacy_cookie_name(), Some("t3_session"));
        store.cookie_name().to_owned()
    };
    let original = cookie_name("/srv/t3-one", "environment-one");
    let moved = cookie_name("/srv/t3-moved", "environment-one");
    let other = cookie_name("/srv/t3-one", "environment-two");
    assert_eq!(moved, original);
    assert_ne!(other, original);
}

#[tokio::test]
async fn keeps_reusable_dev_auth_local_across_disk_backed_stores_and_restarts() {
    let token = "reusable-dev-auth-token-that-is-long-enough";
    let base_a = tempfile::tempdir().unwrap();
    let base_b = tempfile::tempdir().unwrap();

    let a = disk_store(base_a.path(), Some(token));
    let dev_a = a.verify(token).await.unwrap();
    let local = a.issue(subject("environment-a")).await.unwrap();
    let ticket = a
        .issue_web_socket_token(&local.session_id, IssueWebSocketTokenInput::default())
        .unwrap();
    assert!(a.revoke(&dev_a.session_id).await.unwrap());
    drop(a);

    let b = disk_store(base_b.path(), Some(token));
    let dev_b = b.verify(token).await.unwrap();
    assert_eq!(dev_b.session_id, dev_a.session_id);
    assert_eq!(
        b.verify(&local.token).await.unwrap_err().tag(),
        "InvalidSessionTokenSignatureError"
    );
    assert_eq!(
        b.verify_web_socket_token(&ticket.token)
            .await
            .unwrap_err()
            .tag(),
        "InvalidWebSocketTokenSignatureError"
    );
    drop(b);

    let reopened_b = disk_store(base_b.path(), Some(token));
    let dev = reopened_b.verify(token).await.unwrap();
    assert_eq!(dev.session_id, dev_a.session_id);
    assert_eq!(dev.subject, "reusable-dev-token");
    assert_eq!(
        dev.client,
        json!({ "label": "Reusable dev token", "deviceType": "unknown" })
    );
    let ticket = reopened_b
        .issue_web_socket_token(&dev.session_id, IssueWebSocketTokenInput::default())
        .unwrap();
    let verified = reopened_b
        .verify_web_socket_token(&ticket.token)
        .await
        .unwrap();
    assert_eq!(verified.session.session_id, dev.session_id);

    let reopened_a = disk_store(base_a.path(), Some(token));
    assert_eq!(
        reopened_a.verify(token).await.unwrap_err().tag(),
        "SessionTokenRevokedError"
    );
}

#[tokio::test]
async fn invalidates_old_dev_credentials_and_tickets_after_rotation_or_removal() {
    let base = tempfile::tempdir().unwrap();
    let old_token = "old-reusable-dev-auth-token-that-is-long-enough";
    let new_token = "new-reusable-dev-auth-token-that-is-long-enough";
    let ticket_for = async |store: &SessionStore, token: &str| {
        let dev = store.verify(token).await.unwrap();
        let ticket = store
            .issue_web_socket_token(&dev.session_id, IssueWebSocketTokenInput::default())
            .unwrap();
        (dev.session_id, ticket.token)
    };
    let assert_gone = async |store: &SessionStore, token: &str, session_id: &str, ticket: &str| {
        assert_eq!(
            store.verify(token).await.unwrap_err().tag(),
            "MalformedSessionTokenError"
        );
        assert_eq!(
            store
                .verify_web_socket_token(ticket)
                .await
                .unwrap_err()
                .tag(),
            "UnknownWebSocketSessionError"
        );
        let active = store.list_active().await.unwrap();
        assert!(active.iter().any(|row| row.session_id == session_id));
    };

    let initial = disk_store(base.path(), Some(old_token));
    let (old_id, old_ticket) = ticket_for(&initial, old_token).await;
    drop(initial);

    let rotated = disk_store(base.path(), Some(new_token));
    assert_gone(&rotated, old_token, &old_id, &old_ticket).await;
    let (new_id, new_ticket) = ticket_for(&rotated, new_token).await;
    drop(rotated);

    let removed = disk_store(base.path(), None);
    assert_gone(&removed, new_token, &new_id, &new_ticket).await;
}

#[tokio::test]
async fn carries_a_runtime_mode_ceiling_only_on_sessions_issued_with_one() {
    let test = fixture();
    let bearer = |runtime_mode_ceiling| IssueSessionInput {
        method: Some("bearer-access-token".to_owned()),
        runtime_mode_ceiling,
        ..subject("mcp-client")
    };
    let capped = test.issue(bearer(Some(RuntimeMode::Auto))).await;
    let uncapped = test.issue(bearer(None)).await;
    let ceiling = async |token: &str| test.store.verify(token).await.unwrap().runtime_mode_ceiling;
    assert_eq!(ceiling(&capped.token).await, Some(RuntimeMode::Auto));
    assert_eq!(ceiling(&uncapped.token).await, None);
}

#[tokio::test]
async fn takes_scopes_from_the_session_record() {
    let test = fixture();
    let legacy_scopes = owned(&["orchestration:read", "terminal:operate", "review:write"]);
    let issued = test
        .issue(IssueSessionInput {
            scopes: Some(legacy_scopes.clone()),
            ..subject("one-time-token")
        })
        .await;
    let (payload, _) = issued.token.split_once('.').unwrap();
    let current_claims = base64_url_decode_utf8(payload).unwrap();
    assert!(current_claims.contains(r#""v":1"#));
    let legacy_token = test.sign(&current_claims.replace(r#""v":1"#, r#""v":2"#));
    let scopes_json = serde_json::to_string(&legacy_scopes).unwrap();
    let edited_claims = current_claims.replace(&scopes_json, r#"["access:write"]"#);
    assert_ne!(edited_claims, current_claims);
    let edited_token = test.sign(&edited_claims);
    for token in [&issued.token, &legacy_token, &edited_token] {
        assert_eq!(
            test.store.verify(token).await.unwrap().scopes,
            legacy_scopes
        );
    }
}

fn desktop_bearer(replace: bool) -> IssueSessionInput {
    IssueSessionInput {
        method: Some("bearer-access-token".to_owned()),
        replace_active_for_subject_and_method: replace,
        ..subject("desktop-bootstrap")
    }
}

#[tokio::test]
async fn atomically_replaces_active_sessions_with_the_same_subject_and_method() {
    let test = fixture();
    let browser = test.issue(subject("desktop-bootstrap")).await;
    let (first, second) = tokio::join!(
        test.store.issue(desktop_bearer(true)),
        test.store.issue(desktop_bearer(true)),
    );
    let active = test.listed().await;
    assert_eq!(active.len(), 2);
    assert!(
        active
            .iter()
            .any(|entry| entry.session_id == browser.session_id)
    );
    let bearers = active
        .iter()
        .filter(|entry| {
            entry.subject == "desktop-bootstrap" && entry.method == "bearer-access-token"
        })
        .count();
    assert_eq!(bearers, 1);
    let first = test.store.verify(&first.unwrap().token).await;
    let second = test.store.verify(&second.unwrap().token).await;
    assert!(first.is_ok() != second.is_ok());
}

#[tokio::test]
async fn keeps_the_previous_desktop_session_valid_when_replacement_fails() {
    let test = fixture();
    let previous = test.issue(desktop_bearer(false)).await;
    test.execute(REJECT_INSERT);
    let error = test.store.issue(desktop_bearer(true)).await.unwrap_err();
    assert_eq!(error.tag(), "SessionCredentialIssueError");
    let verified = test.store.verify(&previous.token).await.unwrap();
    assert_eq!(verified.session_id, previous.session_id);
    assert_eq!(test.listed_ids().await, [previous.session_id]);
}

#[tokio::test]
async fn keeps_existing_browser_sessions_valid_when_replacement_cannot_insert_or_revoke() {
    for trigger in [REJECT_INSERT, REJECT_REVOCATION] {
        let test = fixture();
        let previous = test.issue(subject("one-time-token")).await;
        let unrelated = test.issue(subject("one-time-token")).await;
        test.execute(trigger);
        let mut changes = test.store.stream_changes();
        let error = test
            .store
            .issue(IssueSessionInput {
                scopes: Some(owned(&["orchestration:read"])),
                replace_session_id: Some(previous.session_id.clone()),
                ..subject("replacement-pairing")
            })
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "SessionCredentialIssueError");
        for session in [&previous, &unrelated] {
            let verified = test.store.verify(&session.token).await.unwrap();
            assert_eq!(verified.session_id, session.session_id);
        }
        let mut expected = vec![previous.session_id.clone(), unrelated.session_id];
        expected.sort();
        assert_eq!(test.listed_ids().await, expected);

        // The refused replacement was never announced: the next change is this one.
        test.store.mark_connected(&previous.session_id).await;
        assert_eq!(
            next_upsert(&mut changes).await.session_id,
            previous.session_id
        );
    }
}

#[tokio::test]
async fn rejects_websocket_tokens_once_the_parent_session_has_expired() {
    let test = fixture();
    let issued = test
        .issue(IssueSessionInput {
            method: Some("bearer-access-token".to_owned()),
            ttl: Some(duration(SECOND)),
            ..subject("short-lived")
        })
        .await;
    let websocket = test
        .store
        .issue_web_socket_token(&issued.session_id, IssueWebSocketTokenInput::default())
        .unwrap();
    test.clock.advance(2 * SECOND);
    assert_eq!(
        test.store
            .verify_web_socket_token(&websocket.token)
            .await
            .unwrap_err(),
        SessionCredentialInvalidError::WebSocketSessionExpiredError {
            session_id: issued.session_id,
            expires_at_ms: issued.expires_at_ms,
            observed_at_ms: issued.expires_at_ms + SECOND,
        }
        .into()
    );
}

#[tokio::test]
async fn extends_a_session_once_per_step_and_refuses_one_that_has_ended() {
    let test = fixture();
    let step = duration(DAY);
    let issued = test.issue(subject("owner")).await;
    let idle = test.issue(subject("owner")).await;
    let extend = async |session: &IssuedSession, expires_at_ms: i64| {
        test.store
            .extend(&session.session_id, expires_at_ms, step)
            .await
            .unwrap()
    };
    let stored = async || {
        let active = test.listed().await;
        let row = active
            .iter()
            .find(|entry| entry.session_id == issued.session_id);
        row.unwrap().expires_at_ms
    };

    // Less than a step short: the row keeps its expiry.
    let near = issued.expires_at_ms + 12 * HOUR;
    assert_eq!(extend(&issued, near).await, Some(issued.expires_at_ms));
    assert_eq!(stored().await, issued.expires_at_ms);

    let renewed = issued.expires_at_ms + 20 * DAY;
    assert_eq!(extend(&issued, renewed).await, Some(renewed));
    // A second use that read the old expiry finds the row renewed and takes its deadline.
    let overlapping = renewed + MINUTE;
    assert_eq!(extend(&issued, overlapping).await, Some(renewed));
    assert_eq!(stored().await, renewed);

    assert!(test.store.revoke(&issued.session_id).await.unwrap());
    assert_eq!(extend(&issued, overlapping).await, None);

    test.clock.set(idle.expires_at_ms);
    assert_eq!(extend(&idle, idle.expires_at_ms + 30 * DAY).await, None);
}

#[tokio::test]
async fn lists_active_sessions_tracks_connectivity_and_revokes_other_sessions() {
    let test = fixture();
    let administrative = test
        .issue(IssueSessionInput {
            scopes: Some(owned(&["orchestration:read", "access:write"])),
            client: Some(json!({
                "label": "Desktop app",
                "deviceType": "desktop",
                "os": "macOS",
                "browser": "Electron",
            })),
            ..subject("desktop-bootstrap")
        })
        .await;
    let phone = json!({
        "label": "Julius iPhone",
        "ipAddress": "192.168.1.88",
        "deviceType": "mobile",
        "os": "iOS",
        "browser": "Safari",
    });
    let client = test
        .issue(IssueSessionInput {
            scopes: Some(owned(&["orchestration:read"])),
            client: Some(phone.clone()),
            ..subject("one-time-token")
        })
        .await;
    let client_web_socket = test
        .store
        .issue_web_socket_token(&client.session_id, IssueWebSocketTokenInput::default())
        .unwrap();

    test.store.mark_connected(&client.session_id).await;
    let before_revoke = test.listed().await;
    test.clock.advance(1);
    let revoked = test
        .store
        .revoke_all_except(&administrative.session_id)
        .await;
    let after_revoke = test.listed().await;
    let find = |session_id: &str| {
        before_revoke
            .iter()
            .find(|entry| entry.session_id == session_id)
            .unwrap()
    };

    assert_eq!(before_revoke.len(), 2);
    assert!(find(&client.session_id).connected);
    assert_eq!(find(&client.session_id).last_connected_at_ms, Some(START));
    assert_eq!(find(&client.session_id).client, phone);
    assert!(!find(&administrative.session_id).connected);
    assert_eq!(
        find(&administrative.session_id).client["deviceType"],
        "desktop"
    );
    assert_eq!(revoked.unwrap(), 1);
    assert_eq!(after_revoke.len(), 1);
    assert_eq!(after_revoke[0].session_id, administrative.session_id);
    assert_eq!(
        test.store.verify(&client.token).await.unwrap_err(),
        SessionCredentialInvalidError::SessionTokenRevokedError {
            session_id: client.session_id.clone(),
            revoked_at_ms: START + 1,
        }
        .into()
    );
    assert_eq!(
        test.store
            .verify_web_socket_token(&client_web_socket.token)
            .await
            .unwrap_err(),
        SessionCredentialInvalidError::WebSocketSessionRevokedError {
            session_id: client.session_id,
            revoked_at_ms: START + 1,
        }
        .into()
    );
}

// The cases below are not in SessionStore.test.ts.

#[test]
fn every_error_keeps_its_tag_and_message() {
    use SessionCredentialInternalError as Internal;
    use SessionCredentialInvalidError as Invalid;
    let session_id = || "session".to_owned();
    let cause = || "disk secret".to_owned();
    let expired = (1, 2);
    let invalid = [
        (
            Invalid::MalformedSessionTokenError,
            "MalformedSessionTokenError",
            "Malformed session token.",
        ),
        (
            Invalid::InvalidSessionTokenSignatureError,
            "InvalidSessionTokenSignatureError",
            "Invalid session token signature.",
        ),
        (
            Invalid::InvalidSessionTokenPayloadError,
            "InvalidSessionTokenPayloadError",
            "Invalid session token payload.",
        ),
        (
            Invalid::SessionTokenExpiredError {
                session_id: session_id(),
                expires_at_ms: expired.0,
                observed_at_ms: expired.1,
            },
            "SessionTokenExpiredError",
            "Session token expired.",
        ),
        (
            Invalid::UnknownSessionTokenError {
                session_id: session_id(),
            },
            "UnknownSessionTokenError",
            "Unknown session token.",
        ),
        (
            Invalid::SessionTokenNotRenewableError {
                session_id: session_id(),
            },
            "SessionTokenNotRenewableError",
            "Session token cannot be renewed with this key.",
        ),
        (
            Invalid::SessionTokenRevokedError {
                session_id: session_id(),
                revoked_at_ms: 1,
            },
            "SessionTokenRevokedError",
            "Session token revoked.",
        ),
        (
            Invalid::InvalidSessionExpirationClaimError {
                session_id: session_id(),
                expiration_claim: 1e300,
            },
            "InvalidSessionExpirationClaimError",
            "Invalid `exp` claim",
        ),
        (
            Invalid::MalformedWebSocketTokenError,
            "MalformedWebSocketTokenError",
            "Malformed websocket token.",
        ),
        (
            Invalid::InvalidWebSocketTokenSignatureError,
            "InvalidWebSocketTokenSignatureError",
            "Invalid websocket token signature.",
        ),
        (
            Invalid::InvalidWebSocketTokenPayloadError,
            "InvalidWebSocketTokenPayloadError",
            "Invalid websocket token payload.",
        ),
        (
            Invalid::WebSocketTokenExpiredError {
                session_id: session_id(),
                expires_at_ms: expired.0,
                observed_at_ms: expired.1,
            },
            "WebSocketTokenExpiredError",
            "Websocket token expired.",
        ),
        (
            Invalid::UnknownWebSocketSessionError {
                session_id: session_id(),
            },
            "UnknownWebSocketSessionError",
            "Unknown websocket session.",
        ),
        (
            Invalid::WebSocketSessionExpiredError {
                session_id: session_id(),
                expires_at_ms: expired.0,
                observed_at_ms: expired.1,
            },
            "WebSocketSessionExpiredError",
            "Websocket session expired.",
        ),
        (
            Invalid::WebSocketSessionRevokedError {
                session_id: session_id(),
                revoked_at_ms: 1,
            },
            "WebSocketSessionRevokedError",
            "Websocket session revoked.",
        ),
    ];
    for (error, tag, message) in invalid {
        let error = SessionCredentialError::from(error);
        assert_eq!((error.tag(), error.to_string().as_str()), (tag, message));
        assert!(is_session_credential_invalid_error(&error));
    }
    let internal = [
        (
            Internal::SessionClaimsEncodingError {
                session_id: session_id(),
                operation: ClaimsEncodingOperation::EncodeSessionClaims,
                cause: cause(),
            },
            "SessionClaimsEncodingError",
            "Failed to encode claims",
        ),
        (
            Internal::SessionCredentialIssueError {
                session_id: None,
                cause: cause(),
            },
            "SessionCredentialIssueError",
            "Failed to issue session credential.",
        ),
        (
            Internal::SessionCredentialVerificationError {
                session_id: session_id(),
                cause: cause(),
            },
            "SessionCredentialVerificationError",
            "Failed to verify session credential.",
        ),
        (
            Internal::WebSocketTokenIssueError {
                session_id: session_id(),
                cause: cause(),
            },
            "WebSocketTokenIssueError",
            "Failed to issue websocket token.",
        ),
        (
            Internal::WebSocketTokenVerificationError {
                session_id: session_id(),
                cause: cause(),
            },
            "WebSocketTokenVerificationError",
            "Failed to verify websocket token.",
        ),
        (
            Internal::ActiveSessionsListError { cause: cause() },
            "ActiveSessionsListError",
            "Failed to list active sessions.",
        ),
        (
            Internal::SessionRevocationError {
                session_id: session_id(),
                cause: cause(),
            },
            "SessionRevocationError",
            "Failed to revoke session.",
        ),
        (
            Internal::OtherSessionsRevocationError {
                current_session_id: session_id(),
                cause: cause(),
            },
            "OtherSessionsRevocationError",
            "Failed to revoke other sessions.",
        ),
        (
            Internal::ProofKeySessionsError {
                operation: ProofKeySessionsOperation::Lookup,
                cause: cause(),
            },
            "ProofKeySessionsError",
            "Failed to lookup sessions by proof key.",
        ),
        (
            Internal::ProofKeySessionsError {
                operation: ProofKeySessionsOperation::Revoke,
                cause: cause(),
            },
            "ProofKeySessionsError",
            "Failed to revoke sessions by proof key.",
        ),
    ];
    for (error, tag, message) in internal {
        assert_eq!(error.cause(), "disk secret");
        let error = SessionCredentialError::from(error);
        assert_eq!((error.tag(), error.to_string().as_str()), (tag, message));
        assert!(!is_session_credential_invalid_error(&error));
    }
}

#[tokio::test]
async fn debug_output_and_changes_never_hold_a_token() {
    let test = fixture();
    let mut changes = test.store.stream_changes();
    let issued = test.issue(renewable_input()).await;
    let verified = test.store.verify(&issued.token).await.unwrap();
    assert_eq!(verified.token, issued.token);
    let ticket = test
        .store
        .issue_web_socket_token(&issued.session_id, IssueWebSocketTokenInput::default())
        .unwrap();
    let verified_ticket = test
        .store
        .verify_web_socket_token(&ticket.token)
        .await
        .unwrap();
    assert_eq!(verified_ticket.session.token, ticket.token);
    let change = next(&mut changes).await;
    let mut tampered = issued.token.clone();
    tampered.push('A');
    let refused = test.store.verify(&tampered).await.unwrap_err();
    let printed = format!(
        "{issued:?} {verified:?} {ticket:?} {verified_ticket:?} {change:?} {refused:?} {refused}"
    );
    assert!(printed.contains(&issued.session_id));
    for token in [&issued.token, &ticket.token] {
        for part in token.split('.') {
            assert!(!printed.contains(part), "{printed}");
        }
    }
}

#[tokio::test]
async fn a_token_ends_at_its_expiry_and_not_a_millisecond_before() {
    let test = fixture();
    let issued = test.issue(relay_session_input()).await;
    let verified = test.store.verify(&issued.token).await.unwrap();
    assert_eq!(verified.expires_at_ms, START + HOUR);
    test.clock.set(START + HOUR - 5 * MINUTE);
    let ticket = test
        .store
        .issue_web_socket_token(
            &issued.session_id,
            IssueWebSocketTokenInput {
                ttl: Some(duration(MINUTE)),
                ..IssueWebSocketTokenInput::default()
            },
        )
        .unwrap();
    test.clock.set(ticket.expires_at_ms - 1);
    assert!(
        test.store
            .verify_web_socket_token(&ticket.token)
            .await
            .is_ok()
    );
    test.clock.set(ticket.expires_at_ms);
    assert_eq!(
        test.store
            .verify_web_socket_token(&ticket.token)
            .await
            .unwrap_err()
            .tag(),
        "WebSocketTokenExpiredError"
    );
    let ticket = test
        .store
        .issue_web_socket_token(&issued.session_id, IssueWebSocketTokenInput::default())
        .unwrap();
    assert!(ticket.expires_at_ms > START + HOUR);
    test.clock.set(START + HOUR - 1);
    assert!(test.store.verify(&issued.token).await.is_ok());
    let ticket_session = async || test.store.verify_web_socket_token(&ticket.token).await;
    assert!(ticket_session().await.is_ok());
    test.clock.set(START + HOUR);
    assert_eq!(
        ticket_session().await.unwrap_err().tag(),
        "WebSocketSessionExpiredError"
    );
    assert_eq!(
        test.store.verify(&issued.token).await.unwrap_err(),
        SessionCredentialInvalidError::SessionTokenExpiredError {
            session_id: issued.session_id,
            expires_at_ms: START + HOUR,
            observed_at_ms: START + HOUR,
        }
        .into()
    );
}

#[tokio::test]
async fn a_token_of_one_kind_is_refused_as_the_other() {
    let test = fixture();
    let issued = test.issue(subject("owner")).await;
    let ticket = test
        .store
        .issue_web_socket_token(&issued.session_id, IssueWebSocketTokenInput::default())
        .unwrap();
    assert_eq!(
        test.store.verify(&ticket.token).await.unwrap_err().tag(),
        "InvalidSessionTokenPayloadError"
    );
    assert_eq!(
        test.store
            .verify_web_socket_token(&issued.token)
            .await
            .unwrap_err()
            .tag(),
        "InvalidWebSocketTokenPayloadError"
    );
}

#[tokio::test]
async fn a_peer_link_lives_as_long_as_its_row() {
    let test = fixture();
    let issued = test
        .issue(IssueSessionInput {
            peer_link: true,
            ttl: Some(duration(HOUR)),
            ..subject("peer")
        })
        .await;
    let moved = START + 3 * HOUR;
    let extended = test
        .store
        .extend(&issued.session_id, moved, duration(MINUTE))
        .await
        .unwrap();
    assert_eq!(extended, Some(moved));
    test.clock.set(moved - 1);
    let verified = test.store.verify(&issued.token).await.unwrap();
    assert!(verified.peer_link);
    assert_eq!(verified.expires_at_ms, moved);
    test.clock.set(moved);
    assert_eq!(
        test.store.verify(&issued.token).await.unwrap_err().tag(),
        "SessionTokenExpiredError"
    );
}

#[tokio::test]
async fn renews_an_expired_token_on_the_same_session_and_keeps_its_claims() {
    let test = fixture();
    let issued = test
        .issue(IssueSessionInput {
            runtime_mode_ceiling: Some(RuntimeMode::Auto),
            ..renewable_input()
        })
        .await;
    assert_eq!(issued.expires_at_ms, START + HOUR);
    let (payload, _) = issued.token.split_once('.').unwrap();
    let old_claims = base64_url_decode_utf8(payload)
        .unwrap()
        .replace(r#""v":1"#, r#""v":2"#);
    let legacy_token = test.sign(&old_claims);

    test.clock.set(START + 2 * HOUR - 1);
    assert_eq!(
        test.store.verify(&legacy_token).await.unwrap_err().tag(),
        "SessionTokenExpiredError"
    );
    let mut changes = test.store.stream_changes();
    let renewed = test
        .store
        .renew(&legacy_token, renewal(proof_accepted()))
        .await
        .unwrap();
    let now = test.clock.now();
    assert_eq!(renewed.session_id, issued.session_id);
    assert_eq!(renewed.expires_at_ms, now + HOUR);
    assert_eq!(renewed.client, issued.client);
    assert_eq!(renewed.proof_key_thumbprint.as_deref(), Some(RELAY_KEY));
    assert_eq!(
        next_upsert(&mut changes).await.expires_at_ms,
        now + 2 * HOUR
    );
    let (payload, _) = renewed.token.split_once('.').unwrap();
    assert_eq!(
        base64_url_decode_utf8(payload).unwrap(),
        old_claims
            .replace(&format!(r#""iat":{START}"#), &format!(r#""iat":{now}"#))
            .replace(
                &format!(r#""exp":{}"#, START + HOUR),
                &format!(r#""exp":{}"#, now + HOUR)
            )
    );
    let verified = test.store.verify(&renewed.token).await.unwrap();
    assert_eq!(verified.runtime_mode_ceiling, Some(RuntimeMode::Auto));
}

#[tokio::test]
async fn renew_spends_the_proof_only_for_a_token_it_can_renew() {
    let test = fixture();
    let plain = test.issue(relay_session_input()).await;
    let renewable = test.issue(renewable_input()).await;
    let revoked = test.issue(renewable_input()).await;
    assert!(test.store.revoke(&revoked.session_id).await.unwrap());
    let spent = Arc::new(AtomicBool::new(false));
    let refused = async |token: &str, key: &str| {
        let spend = Arc::clone(&spent);
        let input = RenewSessionInput {
            proof_key_thumbprint: key.to_owned(),
            ..renewal(async move {
                spend.store(true, Ordering::SeqCst);
                Ok::<(), String>(())
            })
        };
        let error = refusal(test.store.renew(token, input).await.unwrap_err());
        assert!(!spent.load(Ordering::SeqCst), "{error}");
        error.tag()
    };
    let mut forged = renewable.token.clone();
    forged.push_str("AAAA");

    assert_eq!(
        refused("token", RELAY_KEY).await,
        "MalformedSessionTokenError"
    );
    assert_eq!(
        refused(&forged, RELAY_KEY).await,
        "InvalidSessionTokenSignatureError"
    );
    assert_eq!(
        refused(&test.sign("{}"), RELAY_KEY).await,
        "InvalidSessionTokenPayloadError"
    );
    assert_eq!(
        refused(&plain.token, RELAY_KEY).await,
        "SessionTokenNotRenewableError"
    );
    assert_eq!(
        refused(&renewable.token, "other-proof-key").await,
        "SessionTokenNotRenewableError"
    );
    assert_eq!(
        refused(&revoked.token, RELAY_KEY).await,
        "SessionTokenRevokedError"
    );
    test.clock.set(START + 2 * HOUR);
    assert_eq!(
        refused(&renewable.token, RELAY_KEY).await,
        "SessionTokenExpiredError"
    );
    test.execute("DELETE FROM auth_sessions");
    assert_eq!(
        refused(&renewable.token, RELAY_KEY).await,
        "UnknownSessionTokenError"
    );
}

#[tokio::test]
async fn a_revoke_or_a_refused_proof_stops_a_renewal_half_way() {
    let test = fixture();
    let issued = test.issue(renewable_input()).await;
    let deadline = async || test.listed().await[0].expires_at_ms;

    let error = test
        .store
        .renew(&issued.token, renewal(async { Err::<(), _>("replayed") }))
        .await
        .unwrap_err();
    assert_eq!(error, RenewSessionError::ConsumeProof("replayed"));
    assert_eq!(deadline().await, START + 2 * HOUR);

    let store = test.store.clone();
    let session_id = issued.session_id.clone();
    let revoke_meanwhile = async move {
        assert!(store.revoke(&session_id).await.unwrap());
        Ok::<(), String>(())
    };
    let error = test
        .store
        .renew(&issued.token, renewal(revoke_meanwhile))
        .await
        .unwrap_err();
    assert_eq!(
        refusal(error),
        SessionCredentialInvalidError::SessionTokenNotRenewableError {
            session_id: issued.session_id
        }
    );
}

#[tokio::test]
async fn publishes_replaced_sessions_before_the_session_that_replaces_them() {
    let test = fixture();
    let previous = test.issue(subject("owner")).await;
    test.store.mark_connected(&previous.session_id).await;
    let mut changes = test.store.stream_changes();
    let issued = test
        .issue(IssueSessionInput {
            replace_session_id: Some(previous.session_id.clone()),
            renewal_window: Some(duration(2 * HOUR)),
            ttl: Some(duration(HOUR)),
            ..subject("owner")
        })
        .await;
    assert_eq!(next_removed(&mut changes).await, previous.session_id);
    let upserted = next(&mut changes).await;
    assert_eq!(
        serde_json::to_value(upserted).unwrap(),
        json!({
            "type": "clientUpserted",
            "clientSession": {
                "sessionId": issued.session_id,
                "subject": "owner",
                "scopes": issued.scopes,
                "method": "browser-session-cookie",
                "client": { "deviceType": "unknown" },
                "issuedAt": "2026-01-01T00:00:00.000Z",
                "expiresAt": "2026-01-01T02:00:00.000Z",
                "lastConnectedAt": null,
                "connected": false,
                "current": false,
            },
        })
    );
    // The replaced session is not kept alive by the socket it still had.
    assert_eq!(test.listed_ids().await, [issued.session_id]);
}

#[tokio::test]
async fn counts_the_sockets_of_a_session() {
    let test = fixture();
    let issued = test.issue(relay_session_input()).await;
    let mut changes = test.store.stream_changes();
    let state = |session: AuthClientSession| (session.connected, session.last_connected_at_ms);

    test.store.mark_connected(&issued.session_id).await;
    assert_eq!(state(next_upsert(&mut changes).await), (true, Some(START)));
    test.clock.advance(MINUTE);
    test.store.mark_connected(&issued.session_id).await;
    assert_eq!(state(next_upsert(&mut changes).await), (true, Some(START)));
    test.store.mark_disconnected(&issued.session_id).await;
    assert_eq!(state(next_upsert(&mut changes).await), (true, Some(START)));

    // Past its expiry a session is listed only while a socket is open on it.
    test.clock.set(START + HOUR);
    assert_eq!(
        test.listed_ids().await,
        std::slice::from_ref(&issued.session_id)
    );
    test.store.mark_disconnected(&issued.session_id).await;
    assert_eq!(next_removed(&mut changes).await, issued.session_id);
    assert!(test.listed().await.is_empty());
}

#[tokio::test]
async fn revokes_every_session_of_a_proof_key() {
    let test = fixture();
    let owner = test.issue(subject("owner")).await;
    let first = test.issue(relay_session_input()).await;
    let second = test.issue(relay_session_input()).await;
    let key_of = async |session: &IssuedSession| {
        test.store
            .proof_key_thumbprint_of(&session.session_id)
            .await
            .unwrap()
    };
    assert_eq!(key_of(&first).await.as_deref(), Some(RELAY_KEY));
    assert_eq!(key_of(&owner).await, None);

    let watcher = test.watch(&first.session_id, Some(RELAY_KEY)).await;
    let mut changes = test.store.stream_changes();
    assert_eq!(test.store.revoke_by_proof_key(RELAY_KEY).await.unwrap(), 2);
    let mut removed = [
        next_removed(&mut changes).await,
        next_removed(&mut changes).await,
    ];
    removed.sort();
    let mut expected = [first.session_id, second.session_id];
    expected.sort();
    assert_eq!(removed, expected);
    watcher.closed().await;
    assert_eq!(test.listed_ids().await, [owner.session_id]);
    assert_eq!(test.store.revoke_by_proof_key(RELAY_KEY).await.unwrap(), 0);
}

#[tokio::test]
async fn claims_that_would_not_verify_are_not_issued() {
    let test = fixture();
    let error = test
        .store
        .issue(IssueSessionInput {
            scopes: Some(owned(&["everything"])),
            ..subject("owner")
        })
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "SessionCredentialIssueError");
    assert!(error.cause().starts_with("SessionClaimsEncodingError: "));
    assert!(test.listed().await.is_empty());

    let error = test
        .store
        .issue_web_socket_token(" ", IssueWebSocketTokenInput::default())
        .unwrap_err();
    assert_eq!(error.tag(), "WebSocketTokenIssueError");
    assert!(error.cause().contains("encode_websocket_claims"));
}

#[tokio::test]
async fn a_revoke_between_the_first_read_and_the_first_wait_closes_the_socket() {
    let target = Arc::new(Mutex::new(None::<(SessionStore, String)>));
    let armed = Arc::clone(&target);
    let test = fixture_with(|clock| {
        let sleep = clock.sleep();
        Arc::new(move |duration| {
            let revoke = lock(&armed).take();
            if let Some((store, session_id)) = revoke {
                assert!(futures::executor::block_on(store.revoke(&session_id)).unwrap());
            }
            sleep(duration)
        })
    });
    let client = test.issue(relay_session_input()).await;
    *lock(&target) = Some((test.store.clone(), client.session_id.clone()));
    soon(
        "the invalidation",
        test.store
            .await_invalidation(&client.session_id, Some(RELAY_KEY)),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_dropped_request_still_publishes_the_session_it_wrote() {
    let test = fixture();
    let mut changes = test.store.stream_changes();
    {
        // Held, so that the write cannot end before the request is dropped.
        let _busy = lock(&test.connection);
        let issued = test.store.issue(subject("owner")).now_or_never();
        assert!(issued.is_none());
    }
    let upserted = next_upsert(&mut changes).await;
    assert_eq!(test.listed_ids().await, [upserted.session_id]);
}
