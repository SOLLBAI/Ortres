#![allow(dead_code)]

//! Port of `apps/server/src/persistence/AuthSessions.ts`.
//!
//! A `DateTime.Utc` is held as milliseconds since the epoch (`*_ms`) and stored as
//! `DateTime.formatIso` text, so the SQL compares dates as text. `jiff::Timestamp` would
//! not do: it ends before 9999-12-31T23:59:59.999Z, when the reusable dev session expires.

use ortres_shared::js_text::js_trim;
use rusqlite::{Connection, Row, ToSql, Transaction, TransactionBehavior, params};
use serde_json::Value;

use crate::auth_pairing_links::{
    optional_string_field, schema_error, scopes_json, sqlite_value_to_json, string_field,
    to_persistence_sql_or_decode_error,
};
use crate::errors::{
    AuthSessionRepositoryError, PersistenceDecodeError, PersistenceErrorCorrelation,
    sqlite_error_cause,
};
use crate::payload_scalars::{format_iso_millis, iso_millis};

/// `AuthEnvironmentScope` in `packages/contracts/src/auth.ts`, `review:write` included:
/// it is still decoded from existing credentials.
pub const AUTH_ENVIRONMENT_SCOPES: &[&str] = &[
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "environment:maintain",
    "preview:operate",
    "diagnostics:read",
    "terminal:read",
    "terminal:operate",
    "filesystem:read",
    "filesystem:write",
    "review:write",
    "source-control:write",
    "access:read",
    "access:write",
    "relay:read",
    "relay:write",
    "relay:configure",
];

/// `ServerAuthSessionMethod`.
pub const SESSION_METHODS: &[&str] = &[
    "browser-session-cookie",
    "bearer-access-token",
    "dpop-access-token",
];

/// `AuthClientMetadataDeviceType`.
const DEVICE_TYPES: &[&str] = &["desktop", "mobile", "tablet", "bot", "unknown"];

/// `AuthSessionClientMetadataRecord`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthSessionClientMetadataRecord {
    pub label: Option<String>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub device_type: String,
    pub os: Option<String>,
    pub browser: Option<String>,
}

/// `AuthSessionRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthSessionRecord {
    pub session_id: String,
    pub subject: String,
    pub scopes: Vec<String>,
    pub method: String,
    pub client: AuthSessionClientMetadataRecord,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
    pub last_connected_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
}

/// `CreateAuthSessionInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateAuthSessionInput {
    pub session_id: String,
    pub subject: String,
    pub scopes: Vec<String>,
    pub method: String,
    pub client: AuthSessionClientMetadataRecord,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
    pub proof_key_thumbprint: Option<String>,
}

/// `CreateReplacingActiveAuthSessionInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateReplacingActiveAuthSessionInput {
    pub session: CreateAuthSessionInput,
    pub revoked_at_ms: i64,
    pub replace_session_id: Option<String>,
}

/// `GetAuthSessionByIdInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetAuthSessionByIdInput {
    pub session_id: String,
}

/// `ListActiveAuthSessionsInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListActiveAuthSessionsInput {
    pub now_ms: i64,
    pub connected_session_ids: Option<Vec<String>>,
}

/// `RevokeAuthSessionInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeAuthSessionInput {
    pub session_id: String,
    pub revoked_at_ms: i64,
}

/// `ExtendAuthSessionInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtendAuthSessionInput {
    pub session_id: String,
    pub expires_at_ms: i64,
    pub now_ms: i64,
    /// When set, only a row whose expiry is at or before this is moved.
    pub only_if_expires_by_ms: Option<i64>,
}

/// `RevokeOtherAuthSessionsInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeOtherAuthSessionsInput {
    pub current_session_id: String,
    pub revoked_at_ms: i64,
}

/// `RevokeAuthSessionsByProofKeyInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeAuthSessionsByProofKeyInput {
    pub proof_key_thumbprint: String,
    pub revoked_at_ms: i64,
}

/// `SetAuthSessionLastConnectedAtInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAuthSessionLastConnectedAtInput {
    pub session_id: String,
    pub last_connected_at_ms: i64,
}

/// `AuthSessionRawDbRow`: every column except `sessionId` is `Schema.Unknown`
/// until `decodeAuthSessionDbRow` validates it.
#[derive(Debug, Clone, PartialEq)]
struct AuthSessionRawDbRow {
    session_id: String,
    subject: Value,
    scopes: Value,
    method: Value,
    client_label: Value,
    client_ip_address: Value,
    client_user_agent: Value,
    client_device_type: Value,
    client_os: Value,
    client_browser: Value,
    issued_at: Value,
    expires_at: Value,
    last_connected_at: Value,
    revoked_at: Value,
}

/// A statement's or schema's failure, as the `cause` the TypeScript maps to an error.
type Cause = Value;

fn sql_cause(error: rusqlite::Error) -> Cause {
    sqlite_error_cause(&error)
}

/// `AuthSessionId`, a trimmed string that is not blank, on its way out of a row.
fn session_id_field(value: &Value) -> Result<String, Cause> {
    let text = string_field(value)?;
    let trimmed = js_trim(&text);
    if trimmed.is_empty() {
        return Err(schema_error("a non-blank string"));
    }
    Ok(trimmed.to_owned())
}

fn literal_field(value: &Value, literals: &[&str]) -> Result<String, Cause> {
    let text = string_field(value)?;
    check_literal(&text, literals)?;
    Ok(text)
}

fn check_literal(text: &str, literals: &[&str]) -> Result<(), Cause> {
    if literals.contains(&text) {
        return Ok(());
    }
    let expected: Vec<String> = literals
        .iter()
        .map(|literal| format!("\"{literal}\""))
        .collect();
    Err(schema_error(&expected.join(" | ")))
}

fn date_field(value: &Value) -> Result<i64, Cause> {
    let text = string_field(value)?;
    // `iso_millis` slices by byte, so it only takes ASCII.
    Some(text.as_str())
        .filter(|text| text.is_ascii())
        .and_then(iso_millis)
        .ok_or_else(|| schema_error("a valid UTC DateTime string"))
}

fn optional_date_field(value: &Value) -> Result<Option<i64>, Cause> {
    if value.is_null() {
        Ok(None)
    } else {
        date_field(value).map(Some)
    }
}

fn scopes_field(value: &Value) -> Result<Vec<String>, Cause> {
    let text = string_field(value)?;
    let parsed: Value = serde_json::from_str(&text).map_err(|_| schema_error("JSON string"))?;
    parsed
        .as_array()
        .ok_or_else(|| schema_error("array"))?
        .iter()
        .map(|scope| literal_field(scope, AUTH_ENVIRONMENT_SCOPES))
        .collect()
}

/// `decodeAuthSessionDbRow` followed by `toAuthSessionRecord`.
fn decode_auth_session_db_row(row: &AuthSessionRawDbRow) -> Result<AuthSessionRecord, Cause> {
    Ok(AuthSessionRecord {
        session_id: session_id_field(&Value::String(row.session_id.clone()))?,
        subject: string_field(&row.subject)?,
        scopes: scopes_field(&row.scopes)?,
        method: literal_field(&row.method, SESSION_METHODS)?,
        client: AuthSessionClientMetadataRecord {
            label: optional_string_field(&row.client_label)?,
            ip_address: optional_string_field(&row.client_ip_address)?,
            user_agent: optional_string_field(&row.client_user_agent)?,
            device_type: literal_field(&row.client_device_type, DEVICE_TYPES)?,
            os: optional_string_field(&row.client_os)?,
            browser: optional_string_field(&row.client_browser)?,
        },
        issued_at_ms: date_field(&row.issued_at)?,
        expires_at_ms: date_field(&row.expires_at)?,
        last_connected_at_ms: optional_date_field(&row.last_connected_at)?,
        revoked_at_ms: optional_date_field(&row.revoked_at)?,
    })
}

/// Encoding an `AuthSessionId` checks it without trimming it.
fn check_session_id(session_id: &str) -> Result<(), Cause> {
    if js_trim(session_id) != session_id {
        return Err(schema_error(
            "a string with no leading or trailing whitespace",
        ));
    }
    if session_id.is_empty() {
        return Err(schema_error("a non-blank string"));
    }
    Ok(())
}

fn check_create_input(input: &CreateAuthSessionInput) -> Result<(), Cause> {
    check_session_id(&input.session_id)?;
    for scope in &input.scopes {
        check_literal(scope, AUTH_ENVIRONMENT_SCOPES)?;
    }
    check_literal(&input.method, SESSION_METHODS)?;
    check_literal(&input.client.device_type, DEVICE_TYPES)
}

fn session_correlation(session_id: &str) -> Option<PersistenceErrorCorrelation> {
    Some(PersistenceErrorCorrelation {
        session_id: Some(session_id.to_owned()),
        current_session_id: None,
        pairing_link_id: None,
        thread_id: None,
    })
}

const SELECT_COLUMNS: &str = r#"
        SELECT
          session_id AS "sessionId",
          subject AS "subject",
          scopes AS "scopes",
          method AS "method",
          client_label AS "clientLabel",
          client_ip_address AS "clientIpAddress",
          client_user_agent AS "clientUserAgent",
          client_device_type AS "clientDeviceType",
          client_os AS "clientOs",
          client_browser AS "clientBrowser",
          issued_at AS "issuedAt",
          expires_at AS "expiresAt",
          last_connected_at AS "lastConnectedAt",
          revoked_at AS "revokedAt"
        FROM auth_sessions"#;

/// `AuthSessionRepository` bound to a SQL connection.
///
/// Each write commits in a transaction of its own, so a connection already inside one is
/// refused by SQLite. rusqlite drops the error of an implicit commit that fails while a
/// `RETURNING` statement is reset, which would report a revoke that never happened.
pub struct AuthSessionRepository<'a> {
    connection: &'a Connection,
}

/// `make`.
pub fn make(connection: &Connection) -> AuthSessionRepository<'_> {
    AuthSessionRepository { connection }
}

/// `layer` binds the repository to the connection the caller provides.
pub fn layer(connection: &Connection) -> AuthSessionRepository<'_> {
    make(connection)
}

impl AuthSessionRepository<'_> {
    /// `sql.withTransaction`, which begins immediately (`packages/shared/src/nodeSqliteClient.ts`).
    fn with_transaction<T>(&self, run: impl FnOnce() -> Result<T, Cause>) -> Result<T, Cause> {
        let transaction =
            Transaction::new_unchecked(self.connection, TransactionBehavior::Immediate)
                .map_err(sql_cause)?;
        let value = run()?;
        transaction.commit().map_err(sql_cause)?;
        Ok(value)
    }

    /// `insertSessionRow`.
    fn insert_session_row(
        &self,
        input: &CreateAuthSessionInput,
        ignore_existing: bool,
    ) -> Result<(), Cause> {
        check_create_input(input)?;
        let on_conflict = if ignore_existing {
            "ON CONFLICT(session_id) DO NOTHING"
        } else {
            ""
        };
        self.connection
            .execute(
                &format!(
                    r#"
        INSERT INTO auth_sessions (
          session_id,
          subject,
          scopes,
          method,
          client_label,
          client_ip_address,
          client_user_agent,
          client_device_type,
          client_os,
          client_browser,
          issued_at,
          expires_at,
          revoked_at,
          proof_key_thumbprint
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, ?13)
        {on_conflict}
      "#
                ),
                params![
                    input.session_id,
                    input.subject,
                    scopes_json(&input.scopes).map_err(sql_cause)?,
                    input.method,
                    input.client.label,
                    input.client.ip_address,
                    input.client.user_agent,
                    input.client.device_type,
                    input.client.os,
                    input.client.browser,
                    format_iso_millis(input.issued_at_ms),
                    format_iso_millis(input.expires_at_ms),
                    input.proof_key_thumbprint,
                ],
            )
            .map(|_| ())
            .map_err(sql_cause)
    }

    fn session_rows(
        &self,
        sql: &str,
        parameters: &[&dyn ToSql],
    ) -> Result<Vec<AuthSessionRawDbRow>, Cause> {
        let mut statement = self.connection.prepare(sql).map_err(sql_cause)?;
        let mut rows = statement.query(parameters).map_err(sql_cause)?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(sql_cause)? {
            out.push(raw_row_from_row(row)?);
        }
        Ok(out)
    }

    /// The one column a statement returns, still undecoded.
    fn column(&self, sql: &str, parameters: &[&dyn ToSql]) -> Result<Vec<Value>, Cause> {
        let mut statement = self.connection.prepare(sql).map_err(sql_cause)?;
        let rows = statement
            .query_map(parameters, |row| row.get(0).map(sqlite_value_to_json))
            .map_err(sql_cause)?;
        rows.collect::<Result<_, _>>().map_err(sql_cause)
    }

    /// A write that returns the ids of the rows it changed. A row that does not decode
    /// fails the call after the write is committed, as it does in Node.
    fn changed_session_ids(
        &self,
        sql: &str,
        parameters: &[&dyn ToSql],
    ) -> Result<Vec<String>, Cause> {
        self.with_transaction(|| self.column(sql, parameters))?
            .iter()
            .map(session_id_field)
            .collect()
    }

    /// `revokeActiveSessionsForReplacement`.
    fn revoke_active_sessions_for_replacement(
        &self,
        input: &CreateReplacingActiveAuthSessionInput,
    ) -> Result<Vec<String>, Cause> {
        let (target, value) = match &input.replace_session_id {
            None => ("subject = ?2", &input.session.subject),
            Some(session_id) => {
                check_session_id(session_id)?;
                ("session_id = ?2", session_id)
            }
        };
        self.column(
            &format!(
                r#"
        UPDATE auth_sessions
        SET revoked_at = ?1
        WHERE {target}
          AND method = ?3
          AND revoked_at IS NULL
          AND expires_at > ?1
        RETURNING session_id AS "sessionId"
      "#
            ),
            &[
                &format_iso_millis(input.revoked_at_ms),
                value,
                &input.session.method,
            ],
        )?
        .iter()
        .map(session_id_field)
        .collect()
    }

    /// `create`.
    pub fn create(&self, input: &CreateAuthSessionInput) -> Result<(), AuthSessionRepositoryError> {
        self.with_transaction(|| self.insert_session_row(input, false))
            .map_err(|cause| {
                to_persistence_sql_or_decode_error(
                    "AuthSessionRepository.create:query",
                    "AuthSessionRepository.create:encodeRequest",
                    session_correlation(&input.session_id),
                    cause,
                )
            })
    }

    /// `createReplacingActive`: the ids of the sessions the new one replaced.
    pub fn create_replacing_active(
        &self,
        input: &CreateReplacingActiveAuthSessionInput,
    ) -> Result<Vec<String>, AuthSessionRepositoryError> {
        self.with_transaction(|| {
            check_create_input(&input.session)?;
            let revoked = self.revoke_active_sessions_for_replacement(input)?;
            self.insert_session_row(&input.session, false)?;
            Ok(revoked)
        })
        .map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthSessionRepository.createReplacingActive:query",
                "AuthSessionRepository.createReplacingActive:encodeRequest",
                session_correlation(&input.session.session_id),
                cause,
            )
        })
    }

    /// `createIfAbsent`.
    pub fn create_if_absent(
        &self,
        input: &CreateAuthSessionInput,
    ) -> Result<(), AuthSessionRepositoryError> {
        self.with_transaction(|| self.insert_session_row(input, true))
            .map_err(|cause| {
                to_persistence_sql_or_decode_error(
                    "AuthSessionRepository.createIfAbsent:query",
                    "AuthSessionRepository.createIfAbsent:encodeRequest",
                    session_correlation(&input.session_id),
                    cause,
                )
            })
    }

    /// `getById`.
    pub fn get_by_id(
        &self,
        input: &GetAuthSessionByIdInput,
    ) -> Result<Option<AuthSessionRecord>, AuthSessionRepositoryError> {
        let read = || {
            check_session_id(&input.session_id)?;
            self.session_rows(
                &format!(
                    "{SELECT_COLUMNS}
        WHERE session_id = ?1
      "
                ),
                &[&input.session_id],
            )?
            .first()
            .map(decode_auth_session_db_row)
            .transpose()
        };
        read().map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthSessionRepository.getById:query",
                "AuthSessionRepository.getById:decodeRow",
                session_correlation(&input.session_id),
                cause,
            )
        })
    }

    /// `listActive`.
    pub fn list_active(
        &self,
        input: &ListActiveAuthSessionsInput,
    ) -> Result<Vec<AuthSessionRecord>, AuthSessionRepositoryError> {
        let connected = input.connected_session_ids.as_deref().unwrap_or_default();
        let read = || {
            for session_id in connected {
                check_session_id(session_id)?;
            }
            // `sql.in` over an empty list is `1=0`.
            let is_connected = if connected.is_empty() {
                "1=0".to_owned()
            } else {
                let placeholders: Vec<String> = (0..connected.len())
                    .map(|index| format!("?{}", index + 2))
                    .collect();
                format!("session_id IN ({})", placeholders.join(","))
            };
            let now = format_iso_millis(input.now_ms);
            let mut parameters: Vec<&dyn ToSql> = vec![&now];
            parameters.extend(connected.iter().map(|session_id| session_id as &dyn ToSql));
            self.session_rows(
                &format!(
                    "{SELECT_COLUMNS}
        WHERE revoked_at IS NULL
          AND (expires_at > ?1 OR {is_connected})
        ORDER BY issued_at DESC, session_id DESC
      "
                ),
                &parameters,
            )
        };
        let rows = read().map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthSessionRepository.listActive:query",
                "AuthSessionRepository.listActive:decodeRows",
                None,
                cause,
            )
        })?;
        rows.iter()
            .map(|row| {
                decode_auth_session_db_row(row).map_err(|cause| {
                    Box::new(PersistenceDecodeError::from_schema_error(
                        "AuthSessionRepository.listActive:decodeRows",
                        cause,
                        session_correlation(&row.session_id),
                    )) as AuthSessionRepositoryError
                })
            })
            .collect()
    }

    /// `revoke`: false when the session is missing or already revoked.
    pub fn revoke(
        &self,
        input: &RevokeAuthSessionInput,
    ) -> Result<bool, AuthSessionRepositoryError> {
        check_session_id(&input.session_id)
            .and_then(|()| {
                self.changed_session_ids(
                    r#"
        UPDATE auth_sessions
        SET revoked_at = ?1
        WHERE session_id = ?2
          AND revoked_at IS NULL
        RETURNING session_id AS "sessionId"
      "#,
                    &[&format_iso_millis(input.revoked_at_ms), &input.session_id],
                )
            })
            .map(|rows| !rows.is_empty())
            .map_err(|cause| {
                to_persistence_sql_or_decode_error(
                    "AuthSessionRepository.revoke:query",
                    "AuthSessionRepository.revoke:decodeRows",
                    session_correlation(&input.session_id),
                    cause,
                )
            })
    }

    /// `extend`: moves a live session's expiry; false when it is revoked, expired, missing
    /// or past `onlyIfExpiresBy`.
    pub fn extend(
        &self,
        input: &ExtendAuthSessionInput,
    ) -> Result<bool, AuthSessionRepositoryError> {
        check_session_id(&input.session_id)
            .and_then(|()| {
                self.changed_session_ids(
                    r#"
        UPDATE auth_sessions
        SET expires_at = ?1
        WHERE session_id = ?2
          AND revoked_at IS NULL
          AND expires_at > ?3
          AND (?4 IS NULL OR expires_at <= ?4)
        RETURNING session_id AS "sessionId"
      "#,
                    &[
                        &format_iso_millis(input.expires_at_ms),
                        &input.session_id,
                        &format_iso_millis(input.now_ms),
                        &input.only_if_expires_by_ms.map(format_iso_millis),
                    ],
                )
            })
            .map(|rows| !rows.is_empty())
            .map_err(|cause| {
                to_persistence_sql_or_decode_error(
                    "AuthSessionRepository.extend:query",
                    "AuthSessionRepository.extend:decodeRows",
                    session_correlation(&input.session_id),
                    cause,
                )
            })
    }

    /// `revokeAllExcept`: the ids of the sessions it revoked.
    pub fn revoke_all_except(
        &self,
        input: &RevokeOtherAuthSessionsInput,
    ) -> Result<Vec<String>, AuthSessionRepositoryError> {
        check_session_id(&input.current_session_id)
            .and_then(|()| {
                self.changed_session_ids(
                    r#"
        UPDATE auth_sessions
        SET revoked_at = ?1
        WHERE session_id <> ?2
          AND revoked_at IS NULL
        RETURNING session_id AS "sessionId"
      "#,
                    &[
                        &format_iso_millis(input.revoked_at_ms),
                        &input.current_session_id,
                    ],
                )
            })
            .map_err(|cause| {
                to_persistence_sql_or_decode_error(
                    "AuthSessionRepository.revokeAllExcept:query",
                    "AuthSessionRepository.revokeAllExcept:decodeRows",
                    Some(PersistenceErrorCorrelation {
                        session_id: None,
                        current_session_id: Some(input.current_session_id.clone()),
                        pairing_link_id: None,
                        thread_id: None,
                    }),
                    cause,
                )
            })
    }

    /// `setLastConnectedAt`: a revoked session keeps the time it had.
    pub fn set_last_connected_at(
        &self,
        input: &SetAuthSessionLastConnectedAtInput,
    ) -> Result<(), AuthSessionRepositoryError> {
        self.with_transaction(|| {
            check_session_id(&input.session_id)?;
            self.connection
                .execute(
                    r#"
        UPDATE auth_sessions
        SET last_connected_at = ?1
        WHERE session_id = ?2
          AND revoked_at IS NULL
      "#,
                    params![
                        format_iso_millis(input.last_connected_at_ms),
                        input.session_id
                    ],
                )
                .map_err(sql_cause)
        })
        .map(|_| ())
        .map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthSessionRepository.setLastConnectedAt:query",
                "AuthSessionRepository.setLastConnectedAt:encodeRequest",
                session_correlation(&input.session_id),
                cause,
            )
        })
    }

    /// `getProofKeyThumbprint`.
    pub fn get_proof_key_thumbprint(
        &self,
        input: &GetAuthSessionByIdInput,
    ) -> Result<Option<String>, AuthSessionRepositoryError> {
        let read = || {
            check_session_id(&input.session_id)?;
            self.column(
                r#"
        SELECT proof_key_thumbprint AS "proofKeyThumbprint"
        FROM auth_sessions
        WHERE session_id = ?1
          AND proof_key_thumbprint IS NOT NULL
      "#,
                &[&input.session_id],
            )?
            .first()
            .map(string_field)
            .transpose()
        };
        read().map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthSessionRepository.getProofKeyThumbprint:query",
                "AuthSessionRepository.getProofKeyThumbprint:decodeRows",
                session_correlation(&input.session_id),
                cause,
            )
        })
    }

    /// `revokeByProofKey`: the ids of the sessions it revoked.
    pub fn revoke_by_proof_key(
        &self,
        input: &RevokeAuthSessionsByProofKeyInput,
    ) -> Result<Vec<String>, AuthSessionRepositoryError> {
        self.changed_session_ids(
            r#"
        UPDATE auth_sessions
        SET revoked_at = ?1
        WHERE proof_key_thumbprint = ?2
          AND revoked_at IS NULL
        RETURNING session_id AS "sessionId"
      "#,
            &[
                &format_iso_millis(input.revoked_at_ms),
                &input.proof_key_thumbprint,
            ],
        )
        .map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthSessionRepository.revokeByProofKey:query",
                "AuthSessionRepository.revokeByProofKey:decodeRows",
                None,
                cause,
            )
        })
    }
}

fn raw_row_from_row(row: &Row<'_>) -> Result<AuthSessionRawDbRow, Cause> {
    let column = |index: usize| row.get(index).map(sqlite_value_to_json).map_err(sql_cause);
    Ok(AuthSessionRawDbRow {
        session_id: string_field(&column(0)?)?,
        subject: column(1)?,
        scopes: column(2)?,
        method: column(3)?,
        client_label: column(4)?,
        client_ip_address: column(5)?,
        client_user_agent: column(6)?,
        client_device_type: column(7)?,
        client_os: column(8)?,
        client_browser: column(9)?,
        issued_at: column(10)?,
        expires_at: column(11)?,
        last_connected_at: column(12)?,
        revoked_at: column(13)?,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
