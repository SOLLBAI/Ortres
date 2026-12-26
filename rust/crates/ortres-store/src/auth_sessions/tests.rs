use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::errors::PersistenceSqlError;
use crate::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};

const MINUTE: i64 = 60_000;

fn at(minutes: i64) -> i64 {
    iso_millis("2026-01-01T00:00:00.000Z").unwrap() + minutes * MINUTE
}

fn database() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    connection
}

/// Issued at minute 0, expiring at minute 60.
fn session(session_id: &str) -> CreateAuthSessionInput {
    CreateAuthSessionInput {
        session_id: session_id.to_owned(),
        subject: "browser".to_owned(),
        scopes: vec!["orchestration:read".to_owned(), "review:write".to_owned()],
        method: "browser-session-cookie".to_owned(),
        client: AuthSessionClientMetadataRecord {
            label: Some("Laptop".to_owned()),
            ip_address: Some("192.168.1.2".to_owned()),
            user_agent: None,
            device_type: "desktop".to_owned(),
            os: Some("macOS".to_owned()),
            browser: None,
        },
        issued_at_ms: at(0),
        expires_at_ms: at(60),
        proof_key_thumbprint: None,
    }
}

fn get(connection: &Connection, session_id: &str) -> Option<AuthSessionRecord> {
    make(connection)
        .get_by_id(&GetAuthSessionByIdInput {
            session_id: session_id.to_owned(),
        })
        .unwrap()
}

fn revoked_at(connection: &Connection, session_id: &str) -> Option<i64> {
    get(connection, session_id).unwrap().revoked_at_ms
}

fn revoke(connection: &Connection, session_id: &str, minute: i64) -> bool {
    make(connection)
        .revoke(&RevokeAuthSessionInput {
            session_id: session_id.to_owned(),
            revoked_at_ms: at(minute),
        })
        .unwrap()
}

fn listed(connection: &Connection, minute: i64, connected: Option<&[&str]>) -> Vec<String> {
    make(connection)
        .list_active(&ListActiveAuthSessionsInput {
            now_ms: at(minute),
            connected_session_ids: connected
                .map(|ids| ids.iter().map(|id| (*id).to_owned()).collect()),
        })
        .unwrap()
        .into_iter()
        .map(|record| record.session_id)
        .collect()
}

fn sql_error(error: AuthSessionRepositoryError) -> PersistenceSqlError {
    error
        .downcast_ref::<PersistenceSqlError>()
        .expect("a SQL error")
        .clone()
}

fn decode_error(error: AuthSessionRepositoryError) -> PersistenceDecodeError {
    error
        .downcast_ref::<PersistenceDecodeError>()
        .expect("a decode error")
        .clone()
}

/// Makes every statement of one kind on `auth_sessions` fail.
fn refuse(connection: &Connection, statement: &str) {
    connection
        .execute_batch(&format!(
            "CREATE TRIGGER refuse BEFORE {statement} ON auth_sessions
             BEGIN SELECT RAISE(ABORT, 'refused'); END"
        ))
        .unwrap();
}

#[test]
fn create_stores_every_column_and_refuses_a_second_row_with_the_id() {
    let connection = database();
    let input = CreateAuthSessionInput {
        proof_key_thumbprint: Some("key-1".to_owned()),
        ..session("session-1")
    };
    make(&connection).create(&input).unwrap();

    let stored: (String, String, String, Option<String>) = connection
        .query_row(
            "SELECT scopes, issued_at, expires_at, proof_key_thumbprint FROM auth_sessions",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        stored,
        (
            r#"["orchestration:read","review:write"]"#.to_owned(),
            "2026-01-01T00:00:00.000Z".to_owned(),
            "2026-01-01T01:00:00.000Z".to_owned(),
            Some("key-1".to_owned()),
        )
    );
    assert_eq!(
        get(&connection, "session-1"),
        Some(AuthSessionRecord {
            session_id: input.session_id.clone(),
            subject: input.subject.clone(),
            scopes: input.scopes.clone(),
            method: input.method.clone(),
            client: input.client.clone(),
            issued_at_ms: at(0),
            expires_at_ms: at(60),
            last_connected_at_ms: None,
            revoked_at_ms: None,
        })
    );

    let error = sql_error(make(&connection).create(&input).unwrap_err());
    assert_eq!(error.operation, "AuthSessionRepository.create:query");
    assert_eq!(error.detail, None);
    assert_eq!(error.correlation, session_correlation("session-1"));
    assert_eq!(error.cause.unwrap()["errcode"], json!(1555));
    assert!(connection.is_autocommit());
}

#[test]
fn create_refuses_values_the_request_schema_does_not_allow() {
    let connection = database();
    let valid = session("session-1");
    let mut unknown_scope = valid.clone();
    unknown_scope.scopes.push("everything".to_owned());
    let mut unknown_method = valid.clone();
    unknown_method.method = "password".to_owned();
    let mut unknown_device = valid.clone();
    unknown_device.client.device_type = "watch".to_owned();
    for input in [
        unknown_scope,
        unknown_method,
        unknown_device,
        session(""),
        session(" session-1"),
    ] {
        let error = decode_error(make(&connection).create(&input).unwrap_err());
        assert_eq!(
            error.operation,
            "AuthSessionRepository.create:encodeRequest"
        );
    }
    assert_eq!(listed(&connection, 0, None), Vec::<String>::new());
}

#[test]
fn create_replacing_active_revokes_live_sessions_of_the_same_subject_and_method() {
    let connection = database();
    let repository = make(&connection);
    repository.create(&session("live")).unwrap();
    repository
        .create(&CreateAuthSessionInput {
            expires_at_ms: at(10),
            ..session("expires-now")
        })
        .unwrap();
    repository
        .create(&CreateAuthSessionInput {
            subject: "other".to_owned(),
            ..session("other-subject")
        })
        .unwrap();
    repository
        .create(&CreateAuthSessionInput {
            method: "bearer-access-token".to_owned(),
            ..session("other-method")
        })
        .unwrap();
    repository.create(&session("revoked")).unwrap();
    assert!(revoke(&connection, "revoked", 1));

    let replaced = repository
        .create_replacing_active(&CreateReplacingActiveAuthSessionInput {
            session: session("next"),
            revoked_at_ms: at(10),
            replace_session_id: None,
        })
        .unwrap();
    assert_eq!(replaced, ["live"]);
    assert_eq!(revoked_at(&connection, "live"), Some(at(10)));
    assert_eq!(revoked_at(&connection, "revoked"), Some(at(1)));
    for untouched in ["expires-now", "other-subject", "other-method", "next"] {
        assert_eq!(revoked_at(&connection, untouched), None, "{untouched}");
    }
}

#[test]
fn create_replacing_active_with_a_session_id_revokes_only_that_session() {
    let connection = database();
    let repository = make(&connection);
    repository.create(&session("first")).unwrap();
    repository.create(&session("second")).unwrap();

    let replaced = repository
        .create_replacing_active(&CreateReplacingActiveAuthSessionInput {
            session: session("next"),
            revoked_at_ms: at(10),
            replace_session_id: Some("second".to_owned()),
        })
        .unwrap();
    assert_eq!(replaced, ["second"]);
    assert_eq!(revoked_at(&connection, "first"), None);

    // A session that signs in another way is not replaced, even when it is named.
    let replaced = repository
        .create_replacing_active(&CreateReplacingActiveAuthSessionInput {
            session: CreateAuthSessionInput {
                method: "bearer-access-token".to_owned(),
                ..session("bearer")
            },
            revoked_at_ms: at(10),
            replace_session_id: Some("first".to_owned()),
        })
        .unwrap();
    assert_eq!(replaced, Vec::<String>::new());
    assert_eq!(revoked_at(&connection, "first"), None);
}

#[test]
fn create_replacing_active_keeps_the_old_session_when_the_insert_fails() {
    let connection = database();
    let repository = make(&connection);
    repository.create(&session("first")).unwrap();
    refuse(&connection, "INSERT");

    let error = sql_error(
        repository
            .create_replacing_active(&CreateReplacingActiveAuthSessionInput {
                session: session("next"),
                revoked_at_ms: at(10),
                replace_session_id: None,
            })
            .unwrap_err(),
    );
    assert_eq!(
        error.operation,
        "AuthSessionRepository.createReplacingActive:query"
    );
    assert_eq!(error.correlation, session_correlation("next"));
    assert_eq!(revoked_at(&connection, "first"), None);
    assert!(connection.is_autocommit());
}

#[test]
fn create_if_absent_leaves_an_existing_row_alone() {
    let connection = database();
    let repository = make(&connection);
    repository.create_if_absent(&session("session-1")).unwrap();
    repository
        .create_if_absent(&CreateAuthSessionInput {
            subject: "someone-else".to_owned(),
            ..session("session-1")
        })
        .unwrap();
    assert_eq!(get(&connection, "session-1").unwrap().subject, "browser");
}

#[test]
fn get_by_id_finds_revoked_and_expired_rows_and_nothing_else() {
    let connection = database();
    make(&connection).create(&session("session-1")).unwrap();
    assert!(revoke(&connection, "session-1", 5));
    assert_eq!(
        get(&connection, "session-1").unwrap().revoked_at_ms,
        Some(at(5))
    );
    assert_eq!(get(&connection, "session-2"), None);
}

#[test]
fn a_row_that_does_not_decode_names_its_session_and_never_its_values() {
    for (column, value) in [
        ("scopes", "not json"),
        ("scopes", r#"["secret:scope"]"#),
        ("scopes", r#"{"secret":1}"#),
        ("method", "secret-method"),
        ("client_device_type", "secret-device"),
        ("issued_at", "secret-date"),
        ("expires_at", "sécret-date-of-the-session"),
        ("last_connected_at", ""),
        ("revoked_at", "secret-date"),
    ] {
        let connection = database();
        let repository = make(&connection);
        repository.create(&session("session-1")).unwrap();
        connection
            .execute(
                &format!("UPDATE auth_sessions SET {column} = ?1"),
                params![value],
            )
            .unwrap();

        let error = decode_error(
            repository
                .get_by_id(&GetAuthSessionByIdInput {
                    session_id: "session-1".to_owned(),
                })
                .unwrap_err(),
        );
        assert_eq!(error.operation, "AuthSessionRepository.getById:decodeRow");
        assert_eq!(error.correlation, session_correlation("session-1"));
        assert!(!format!("{error:?}").contains("cret"), "{column}");

        if column != "revoked_at" {
            let error = decode_error(
                repository
                    .list_active(&ListActiveAuthSessionsInput {
                        now_ms: at(0),
                        connected_session_ids: Some(vec!["session-1".to_owned()]),
                    })
                    .unwrap_err(),
            );
            assert_eq!(
                error.operation,
                "AuthSessionRepository.listActive:decodeRows"
            );
            assert_eq!(error.correlation, session_correlation("session-1"));
        }
    }
}

#[test]
fn list_active_orders_by_issue_and_keeps_connected_sessions_past_their_expiry() {
    let connection = database();
    let repository = make(&connection);
    for (session_id, issued, expires) in [
        ("a", 0, 60),
        ("b", 0, 60),
        ("later", 5, 20),
        ("short", 1, 10),
        ("short-connected", 2, 10),
    ] {
        repository
            .create(&CreateAuthSessionInput {
                issued_at_ms: at(issued),
                expires_at_ms: at(expires),
                ..session(session_id)
            })
            .unwrap();
    }
    assert_eq!(
        listed(&connection, 9, None),
        ["later", "short-connected", "short", "b", "a"]
    );
    // Expiry is exclusive: at minute 10 a session that expires at minute 10 is over.
    assert_eq!(listed(&connection, 10, None), ["later", "b", "a"]);
    assert_eq!(listed(&connection, 10, Some(&[])), ["later", "b", "a"]);
    assert_eq!(
        listed(&connection, 10, Some(&["short-connected", "a", "missing"])),
        ["later", "short-connected", "b", "a"]
    );
    assert!(revoke(&connection, "short-connected", 10));
    assert_eq!(
        listed(&connection, 10, Some(&["short-connected"])),
        ["later", "b", "a"]
    );
}

#[test]
fn revoke_answers_whether_a_live_row_changed() {
    let connection = database();
    make(&connection).create(&session("session-1")).unwrap();
    assert!(!revoke(&connection, "missing", 5));
    assert!(revoke(&connection, "session-1", 5));
    assert!(!revoke(&connection, "session-1", 6));
    assert_eq!(revoked_at(&connection, "session-1"), Some(at(5)));
}

#[test]
fn a_write_whose_commit_fails_is_an_error() {
    let connection = database();
    make(&connection).create(&session("session-1")).unwrap();
    // A deferred foreign key is only checked by the commit.
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE parents (id INTEGER PRIMARY KEY);
             CREATE TABLE children (
               parent INTEGER REFERENCES parents(id) DEFERRABLE INITIALLY DEFERRED
             );
             CREATE TRIGGER orphan AFTER UPDATE ON auth_sessions
             BEGIN INSERT INTO children (parent) VALUES (1); END",
        )
        .unwrap();
    let error = sql_error(
        make(&connection)
            .revoke(&RevokeAuthSessionInput {
                session_id: "session-1".to_owned(),
                revoked_at_ms: at(5),
            })
            .unwrap_err(),
    );
    assert_eq!(error.operation, "AuthSessionRepository.revoke:query");
    assert_eq!(revoked_at(&connection, "session-1"), None);
}

#[test]
fn extend_moves_only_a_live_row_inside_its_bound() {
    let connection = database();
    make(&connection).create(&session("session-1")).unwrap();
    let extend = |session_id: &str, expires: i64, now: i64, only_if_expires_by: Option<i64>| {
        make(&connection)
            .extend(&ExtendAuthSessionInput {
                session_id: session_id.to_owned(),
                expires_at_ms: at(expires),
                now_ms: at(now),
                only_if_expires_by_ms: only_if_expires_by.map(at),
            })
            .unwrap()
    };
    let expires_at = || get(&connection, "session-1").unwrap().expires_at_ms;

    assert!(!extend("missing", 120, 0, None));
    assert!(!extend("session-1", 120, 0, Some(59)));
    assert_eq!(expires_at(), at(60));
    assert!(extend("session-1", 120, 0, Some(60)));
    assert_eq!(expires_at(), at(120));
    // Expiry is exclusive: at minute 120 the session is over and cannot come back.
    assert!(!extend("session-1", 180, 120, None));
    assert!(extend("session-1", 180, 119, None));
    assert_eq!(expires_at(), at(180));
    assert!(revoke(&connection, "session-1", 121));
    assert!(!extend("session-1", 240, 122, None));
    assert_eq!(expires_at(), at(180));
}

#[test]
fn revoke_all_except_keeps_the_current_session() {
    let connection = database();
    let repository = make(&connection);
    for session_id in ["current", "other-1", "other-2", "revoked"] {
        repository.create(&session(session_id)).unwrap();
    }
    assert!(revoke(&connection, "revoked", 1));
    let input = RevokeOtherAuthSessionsInput {
        current_session_id: "current".to_owned(),
        revoked_at_ms: at(5),
    };
    let mut revoked = repository.revoke_all_except(&input).unwrap();
    revoked.sort();
    assert_eq!(revoked, ["other-1", "other-2"]);
    assert_eq!(revoked_at(&connection, "current"), None);
    assert_eq!(revoked_at(&connection, "revoked"), Some(at(1)));

    repository.create(&session("other-3")).unwrap();
    refuse(&connection, "UPDATE");
    let error = sql_error(repository.revoke_all_except(&input).unwrap_err());
    assert_eq!(
        error.operation,
        "AuthSessionRepository.revokeAllExcept:query"
    );
    assert_eq!(
        error.correlation.unwrap().current_session_id.as_deref(),
        Some("current")
    );
}

#[test]
fn set_last_connected_at_skips_revoked_sessions() {
    let connection = database();
    let repository = make(&connection);
    repository.create(&session("session-1")).unwrap();
    let connect = |minute: i64| {
        repository
            .set_last_connected_at(&SetAuthSessionLastConnectedAtInput {
                session_id: "session-1".to_owned(),
                last_connected_at_ms: at(minute),
            })
            .unwrap();
        get(&connection, "session-1").unwrap().last_connected_at_ms
    };
    assert_eq!(connect(5), Some(at(5)));
    assert_eq!(connect(6), Some(at(6)));
    assert!(revoke(&connection, "session-1", 7));
    assert_eq!(connect(8), Some(at(6)));
}

#[test]
fn get_proof_key_thumbprint_reads_only_sessions_bound_to_a_key() {
    let connection = database();
    let repository = make(&connection);
    repository.create(&session("unbound")).unwrap();
    repository
        .create(&CreateAuthSessionInput {
            proof_key_thumbprint: Some("key-1".to_owned()),
            ..session("bound")
        })
        .unwrap();
    let thumbprint = |session_id: &str| {
        repository
            .get_proof_key_thumbprint(&GetAuthSessionByIdInput {
                session_id: session_id.to_owned(),
            })
            .unwrap()
    };
    assert_eq!(thumbprint("bound").as_deref(), Some("key-1"));
    assert_eq!(thumbprint("unbound"), None);
    assert_eq!(thumbprint("missing"), None);
}

#[test]
fn revoke_by_proof_key_revokes_every_live_session_of_the_key() {
    let connection = database();
    let repository = make(&connection);
    for (session_id, key) in [
        ("first", Some("key-1")),
        ("second", Some("key-1")),
        ("other-key", Some("key-2")),
        ("unbound", None),
    ] {
        repository
            .create(&CreateAuthSessionInput {
                proof_key_thumbprint: key.map(str::to_owned),
                ..session(session_id)
            })
            .unwrap();
    }
    assert!(revoke(&connection, "first", 1));
    let revoked = repository
        .revoke_by_proof_key(&RevokeAuthSessionsByProofKeyInput {
            proof_key_thumbprint: "key-1".to_owned(),
            revoked_at_ms: at(5),
        })
        .unwrap();
    assert_eq!(revoked, ["second"]);
    assert_eq!(revoked_at(&connection, "other-key"), None);
    assert_eq!(revoked_at(&connection, "unbound"), None);
}

#[test]
fn a_date_past_the_year_9999_boundary_of_the_dev_session_round_trips() {
    let connection = database();
    let expires_at_ms = iso_millis("9999-12-31T23:59:59.999Z").unwrap();
    make(&connection)
        .create(&CreateAuthSessionInput {
            expires_at_ms,
            ..session("dev")
        })
        .unwrap();
    assert_eq!(
        get(&connection, "dev").unwrap().expires_at_ms,
        expires_at_ms
    );
}
