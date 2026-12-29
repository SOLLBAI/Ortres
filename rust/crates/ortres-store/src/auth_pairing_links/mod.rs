#![allow(dead_code)]

//! Port of `apps/server/src/persistence/AuthPairingLinks.ts` lines 1–452 (X277, part 1).
//!
//! Part 1 holds the shared constants, records, inputs, raw row decode and the SQL
//! builders. Service methods wired after line 452 are ported by X278 (#2316).

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::auth_sessions::AUTH_ENVIRONMENT_SCOPES;
use crate::errors::{
    AuthPairingLinkRepositoryError, PersistenceDecodeError, PersistenceErrorCorrelation,
    PersistenceSqlError,
};

/// These subjects are reserved for one kind and level of MCP authorization.
pub const MCP_APPROVAL_SUBJECT_PREFIX: &str = "mcp-approval:";
/// Keep peer-link subjects under the same prefix so older servers refuse them too.
pub const PEER_LINK_PAIRING_SUBJECT_PREFIX: &str = "mcp-approval:peer-link:";

/// `SqliteFlag`: `Schema.Literals([0, 1])`.
pub type SqliteFlag = u8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthPairingLinkMethod {
    DesktopBootstrap,
    OneTimeToken,
}

impl AuthPairingLinkMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DesktopBootstrap => "desktop-bootstrap",
            Self::OneTimeToken => "one-time-token",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "desktop-bootstrap" => Some(Self::DesktopBootstrap),
            "one-time-token" => Some(Self::OneTimeToken),
            _ => None,
        }
    }
}

/// `AuthPairingLinkRecord`. `scopes` and `requestedClient` are JSON columns
/// decoded into structured values.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthPairingLinkRecord {
    pub id: String,
    pub credential: String,
    pub method: AuthPairingLinkMethod,
    pub scopes: Vec<String>,
    pub subject: String,
    pub label: Option<String>,
    pub proof_key_thumbprint: Option<String>,
    pub created_at: String,
    pub expires_at: String,
    pub consumed_at: Option<String>,
    pub revoked_at: Option<String>,
    /// Spendable only once `proofKeyThumbprint` is a trusted Ortres Connect device.
    pub requires_connect_approval: SqliteFlag,
    pub connect_approved: SqliteFlag,
    pub requested_client: Option<Value>,
}

/// `CreateAuthPairingLinkInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateAuthPairingLinkInput {
    pub id: String,
    pub credential: String,
    pub method: AuthPairingLinkMethod,
    pub scopes: Vec<String>,
    pub subject: String,
    pub label: Option<String>,
    pub proof_key_thumbprint: Option<String>,
    pub requires_connect_approval: Option<bool>,
    pub created_at: String,
    pub expires_at: String,
}

/// `ConsumeAuthPairingLinkInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct ConsumeAuthPairingLinkInput {
    pub credential: String,
    pub proof_key_thumbprint: Option<String>,
    pub requested_scopes: Option<Vec<String>>,
    pub required_scopes: Option<Vec<String>>,
    /// Allow a purpose-bound code only when its subject matches the request.
    pub allowed_subject: Option<String>,
    pub consumed_at: String,
    pub now: String,
}

/// `ListActiveAuthPairingLinksInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct ListActiveAuthPairingLinksInput {
    pub now: String,
}

/// `RevokeAuthPairingLinkInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct RevokeAuthPairingLinkInput {
    pub id: String,
    pub revoked_at: String,
}

/// `GetAuthPairingLinkByCredentialInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct GetAuthPairingLinkByCredentialInput {
    pub credential: String,
}

/// `GetActiveAuthPairingLinkByIdInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct GetActiveAuthPairingLinkByIdInput {
    pub id: String,
    pub now: String,
}

/// `FindPendingConnectPairingLinkInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct FindPendingConnectPairingLinkInput {
    pub proof_key_thumbprint: String,
    pub now: String,
}

/// `RevokeUnspentByProofKeyInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct RevokeUnspentByProofKeyInput {
    pub proof_key_thumbprint: Option<String>,
    pub keep_proof_key_thumbprint: Option<String>,
    pub include_unbound: bool,
    pub revoked_at: String,
}

/// `RecordConnectRequestClientInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordConnectRequestClientInput {
    pub id: String,
    pub client: Value,
}

/// `AuthPairingLinkRawDbRow`: every column except `id` is `Schema.Unknown`
/// until `decodeAuthPairingLinkDbRow` validates it.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthPairingLinkRawDbRow {
    pub id: String,
    pub credential: Value,
    pub method: Value,
    pub scopes: Value,
    pub subject: Value,
    pub label: Value,
    pub proof_key_thumbprint: Value,
    pub created_at: Value,
    pub expires_at: Value,
    pub consumed_at: Value,
    pub revoked_at: Value,
    pub requires_connect_approval: Value,
    pub connect_approved: Value,
    pub requested_client: Value,
}

pub(crate) fn schema_error(expected: &str) -> Value {
    json!({ "issue": { "_tag": "Type", "expected": expected } })
}

pub(crate) fn string_field(value: &Value) -> Result<String, Value> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| schema_error("string"))
}

pub(crate) fn optional_string_field(value: &Value) -> Result<Option<String>, Value> {
    if value.is_null() {
        Ok(None)
    } else {
        string_field(value).map(Some)
    }
}

fn flag_field(value: &Value) -> Result<SqliteFlag, Value> {
    match value.as_i64() {
        Some(0) => Ok(0),
        Some(1) => Ok(1),
        _ => Err(schema_error("0 | 1")),
    }
}

/// `AuthEnvironmentScope`: one scope this build does not know refuses the whole row, as in Node.
fn scope_field(value: &Value) -> Result<String, Value> {
    let scope = string_field(value)?;
    if AUTH_ENVIRONMENT_SCOPES.contains(&scope.as_str()) {
        return Ok(scope);
    }
    let expected: Vec<String> = AUTH_ENVIRONMENT_SCOPES
        .iter()
        .map(|known| format!("\"{known}\""))
        .collect();
    Err(schema_error(&expected.join(" | ")))
}

/// `decodeAuthPairingLinkDbRow`.
pub fn decode_auth_pairing_link_db_row(
    row: AuthPairingLinkRawDbRow,
) -> Result<AuthPairingLinkRecord, Value> {
    let credential = string_field(&row.credential)?;
    let method_text = string_field(&row.method)?;
    let method = AuthPairingLinkMethod::parse(&method_text)
        .ok_or_else(|| schema_error("\"desktop-bootstrap\" | \"one-time-token\""))?;
    let scopes_text = string_field(&row.scopes)?;
    let scopes_value: Value =
        serde_json::from_str(&scopes_text).map_err(|_| schema_error("JSON string"))?;
    let scope_items = scopes_value
        .as_array()
        .ok_or_else(|| schema_error("array"))?;
    let mut scopes = Vec::with_capacity(scope_items.len());
    for item in scope_items {
        scopes.push(scope_field(item)?);
    }
    let subject = string_field(&row.subject)?;
    let label = optional_string_field(&row.label)?;
    let proof_key_thumbprint = optional_string_field(&row.proof_key_thumbprint)?;
    let created_at = string_field(&row.created_at)?;
    let expires_at = string_field(&row.expires_at)?;
    let consumed_at = optional_string_field(&row.consumed_at)?;
    let revoked_at = optional_string_field(&row.revoked_at)?;
    let requires_connect_approval = flag_field(&row.requires_connect_approval)?;
    let connect_approved = flag_field(&row.connect_approved)?;
    let requested_client = match &row.requested_client {
        Value::Null => None,
        Value::String(raw) => {
            Some(serde_json::from_str(raw).map_err(|_| schema_error("JSON string"))?)
        }
        _ => return Err(schema_error("string | null")),
    };
    Ok(AuthPairingLinkRecord {
        id: row.id,
        credential,
        method,
        scopes,
        subject,
        label,
        proof_key_thumbprint,
        created_at,
        expires_at,
        consumed_at,
        revoked_at,
        requires_connect_approval,
        connect_approved,
        requested_client,
    })
}

/// `toPersistenceSqlOrDecodeError`: schema errors (values carrying `issue`)
/// become `PersistenceDecodeError`; everything else becomes `PersistenceSqlError`.
pub fn to_persistence_sql_or_decode_error(
    sql_operation: &str,
    decode_operation: &str,
    correlation: Option<PersistenceErrorCorrelation>,
    cause: Value,
) -> AuthPairingLinkRepositoryError {
    if cause.get("issue").is_some() {
        Box::new(PersistenceDecodeError::from_schema_error(
            decode_operation,
            cause,
            correlation,
        ))
    } else {
        Box::new(PersistenceSqlError {
            operation: sql_operation.to_owned(),
            detail: None,
            correlation,
            cause: Some(cause),
        })
    }
}

pub mod get_active_by_id;

pub(crate) fn sqlite_value_to_json(value: rusqlite::types::Value) -> Value {
    match value {
        rusqlite::types::Value::Null => Value::Null,
        rusqlite::types::Value::Integer(number) => json!(number),
        rusqlite::types::Value::Real(number) => json!(number),
        rusqlite::types::Value::Text(text) => Value::String(text),
        rusqlite::types::Value::Blob(bytes) => json!(bytes),
    }
}

fn raw_row_from_row(row: &Row<'_>) -> rusqlite::Result<AuthPairingLinkRawDbRow> {
    Ok(AuthPairingLinkRawDbRow {
        id: row.get(0)?,
        credential: sqlite_value_to_json(row.get(1)?),
        method: sqlite_value_to_json(row.get(2)?),
        scopes: sqlite_value_to_json(row.get(3)?),
        subject: sqlite_value_to_json(row.get(4)?),
        label: sqlite_value_to_json(row.get(5)?),
        proof_key_thumbprint: sqlite_value_to_json(row.get(6)?),
        created_at: sqlite_value_to_json(row.get(7)?),
        expires_at: sqlite_value_to_json(row.get(8)?),
        consumed_at: sqlite_value_to_json(row.get(9)?),
        revoked_at: sqlite_value_to_json(row.get(10)?),
        requires_connect_approval: sqlite_value_to_json(row.get(11)?),
        connect_approved: sqlite_value_to_json(row.get(12)?),
        requested_client: sqlite_value_to_json(row.get(13)?),
    })
}

pub(crate) fn scopes_json(scopes: &[String]) -> rusqlite::Result<String> {
    serde_json::to_string(scopes)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

/// `selectRow`.
pub fn select_row() -> &'static str {
    r#"
    SELECT
      id AS "id",
      credential AS "credential",
      method AS "method",
      scopes AS "scopes",
      subject AS "subject",
      label AS "label",
      proof_key_thumbprint AS "proofKeyThumbprint",
      created_at AS "createdAt",
      expires_at AS "expiresAt",
      consumed_at AS "consumedAt",
      revoked_at AS "revokedAt",
      requires_connect_approval AS "requiresConnectApproval",
      EXISTS (
        SELECT 1 FROM auth_connect_devices
        WHERE auth_connect_devices.proof_key_thumbprint = auth_pairing_links.proof_key_thumbprint
      ) AS "connectApproved",
      requested_client_json AS "requestedClient"
    FROM auth_pairing_links
  "#
}

/// `decodeOptionalRow`.
pub(super) fn decode_optional_row(
    operation: &str,
    row_option: Option<AuthPairingLinkRawDbRow>,
) -> Result<Option<AuthPairingLinkRecord>, AuthPairingLinkRepositoryError> {
    match row_option {
        None => Ok(None),
        Some(row) => {
            let pairing_link_id = row.id.clone();
            decode_auth_pairing_link_db_row(row)
                .map(Some)
                .map_err(|cause| {
                    let correlation = PersistenceErrorCorrelation {
                        session_id: None,
                        current_session_id: None,
                        pairing_link_id: Some(pairing_link_id),
                        thread_id: None,
                    };
                    let error: AuthPairingLinkRepositoryError =
                        Box::new(PersistenceDecodeError::from_schema_error(
                            operation,
                            cause,
                            Some(correlation),
                        ));
                    error
                })
        }
    }
}

/// `AuthPairingLinkRepository` bound to a SQL connection.
pub struct AuthPairingLinkRepository<'a> {
    connection: &'a Connection,
}

/// `make`.
pub fn make(connection: &Connection) -> AuthPairingLinkRepository<'_> {
    AuthPairingLinkRepository { connection }
}

impl<'a> AuthPairingLinkRepository<'a> {
    pub(crate) fn connection(&self) -> &Connection {
        self.connection
    }

    /// `createPairingLinkRow`.
    pub(super) fn create_pairing_link_row(
        &self,
        input: &CreateAuthPairingLinkInput,
    ) -> rusqlite::Result<()> {
        self.connection.execute(
            r#"
            INSERT INTO auth_pairing_links (
              id,
              credential,
              method,
              scopes,
              subject,
              label,
              proof_key_thumbprint,
              requires_connect_approval,
              created_at,
              expires_at,
              consumed_at,
              revoked_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, NULL)
            "#,
            params![
                input.id,
                input.credential,
                input.method.as_str(),
                scopes_json(&input.scopes)?,
                input.subject,
                input.label,
                input.proof_key_thumbprint,
                if input.requires_connect_approval.unwrap_or(false) {
                    1
                } else {
                    0
                },
                input.created_at,
                input.expires_at,
            ],
        )?;
        Ok(())
    }

    /// `consumeAvailablePairingLinkRow`.
    pub(super) fn consume_available_pairing_link_row(
        &self,
        input: &ConsumeAuthPairingLinkInput,
    ) -> rusqlite::Result<Option<AuthPairingLinkRawDbRow>> {
        let requested_scopes = match &input.requested_scopes {
            Some(scopes) => scopes_json(scopes)?,
            None => "[]".to_owned(),
        };
        let required_scopes = match &input.required_scopes {
            Some(scopes) => scopes_json(scopes)?,
            None => "[]".to_owned(),
        };
        let approve_subject_pattern = format!("{MCP_APPROVAL_SUBJECT_PREFIX}%");
        self.connection
            .query_row(
                r#"
                UPDATE auth_pairing_links
                SET consumed_at = ?1
                WHERE credential = ?2
                  AND revoked_at IS NULL
                  AND consumed_at IS NULL
                  AND expires_at > ?3
                  AND (
                    subject NOT LIKE ?4
                    OR subject = ?5
                  )
                  AND (
                    proof_key_thumbprint IS NULL
                    OR proof_key_thumbprint = ?6
                  )
                  AND (
                    requires_connect_approval = 0
                    OR proof_key_thumbprint IN (SELECT proof_key_thumbprint FROM auth_connect_devices)
                  )
                  AND (?7 = 1 OR EXISTS (
                    SELECT 1
                    FROM json_each(?8) AS requested
                    WHERE requested.value IN (
                      SELECT value FROM json_each(auth_pairing_links.scopes)
                    )
                  ))
                  AND NOT EXISTS (
                    SELECT 1
                    FROM json_each(?9) AS required
                    WHERE required.value NOT IN (
                      SELECT value FROM json_each(auth_pairing_links.scopes)
                    )
                  )
                RETURNING
                  id AS "id",
                  credential AS "credential",
                  method AS "method",
                  scopes AS "scopes",
                  subject AS "subject",
                  label AS "label",
                  proof_key_thumbprint AS "proofKeyThumbprint",
                  created_at AS "createdAt",
                  expires_at AS "expiresAt",
                  consumed_at AS "consumedAt",
                  revoked_at AS "revokedAt",
                  requires_connect_approval AS "requiresConnectApproval",
                  EXISTS (
                    SELECT 1 FROM auth_connect_devices
                    WHERE auth_connect_devices.proof_key_thumbprint = auth_pairing_links.proof_key_thumbprint
                  ) AS "connectApproved",
                  requested_client_json AS "requestedClient"
                "#,
                params![
                    input.consumed_at,
                    input.credential,
                    input.now,
                    approve_subject_pattern,
                    input.allowed_subject,
                    input.proof_key_thumbprint,
                    if input.requested_scopes.is_none() { 1 } else { 0 },
                    requested_scopes,
                    required_scopes,
                ],
                raw_row_from_row,
            )
            .optional()
    }

    /// `listActivePairingLinkRows`.
    pub(super) fn list_active_pairing_link_rows(
        &self,
        input: &ListActiveAuthPairingLinksInput,
    ) -> rusqlite::Result<Vec<AuthPairingLinkRawDbRow>> {
        let mut statement = self.connection.prepare(
            r#"
            SELECT
              id AS "id",
              credential AS "credential",
              method AS "method",
              scopes AS "scopes",
              subject AS "subject",
              label AS "label",
              proof_key_thumbprint AS "proofKeyThumbprint",
              created_at AS "createdAt",
              expires_at AS "expiresAt",
              consumed_at AS "consumedAt",
              revoked_at AS "revokedAt",
              requires_connect_approval AS "requiresConnectApproval",
              EXISTS (
                SELECT 1 FROM auth_connect_devices
                WHERE auth_connect_devices.proof_key_thumbprint = auth_pairing_links.proof_key_thumbprint
              ) AS "connectApproved",
              requested_client_json AS "requestedClient"
            FROM auth_pairing_links
            WHERE revoked_at IS NULL
              AND consumed_at IS NULL
              AND expires_at > ?1
            ORDER BY created_at DESC, id DESC
            "#,
        )?;
        let rows = statement.query_map(params![input.now], raw_row_from_row)?;
        rows.collect()
    }

    /// `revokePairingLinkRow`.
    pub(super) fn revoke_pairing_link_row(
        &self,
        input: &RevokeAuthPairingLinkInput,
    ) -> rusqlite::Result<Vec<String>> {
        let mut statement = self.connection.prepare(
            r#"
            UPDATE auth_pairing_links
            SET revoked_at = ?1,
              connect_denied = requires_connect_approval
            WHERE id = ?2
              AND revoked_at IS NULL
              AND consumed_at IS NULL
              AND NOT (
                requires_connect_approval = 1
                AND proof_key_thumbprint IN (SELECT proof_key_thumbprint FROM auth_connect_devices)
              )
            RETURNING id AS "id"
            "#,
        )?;
        let rows = statement.query_map(params![input.revoked_at, input.id], |row| {
            row.get::<_, String>(0)
        })?;
        rows.collect()
    }

    /// `getPairingLinkRowByCredential`.
    pub(super) fn get_pairing_link_row_by_credential(
        &self,
        input: &GetAuthPairingLinkByCredentialInput,
    ) -> rusqlite::Result<Option<AuthPairingLinkRawDbRow>> {
        self.connection
            .query_row(
                r#"
                SELECT
                  id AS "id",
                  credential AS "credential",
                  method AS "method",
                  scopes AS "scopes",
                  subject AS "subject",
                  label AS "label",
                  proof_key_thumbprint AS "proofKeyThumbprint",
                  created_at AS "createdAt",
                  expires_at AS "expiresAt",
                  consumed_at AS "consumedAt",
                  revoked_at AS "revokedAt",
                  requires_connect_approval AS "requiresConnectApproval",
                  EXISTS (
                    SELECT 1 FROM auth_connect_devices
                    WHERE auth_connect_devices.proof_key_thumbprint = auth_pairing_links.proof_key_thumbprint
                  ) AS "connectApproved",
                  requested_client_json AS "requestedClient"
                FROM auth_pairing_links
                WHERE credential = ?1
                "#,
                params![input.credential],
                raw_row_from_row,
            )
            .optional()
    }

    /// `getActivePairingLinkRowById`.
    pub(super) fn get_active_pairing_link_row_by_id(
        &self,
        input: &GetActiveAuthPairingLinkByIdInput,
    ) -> rusqlite::Result<Option<AuthPairingLinkRawDbRow>> {
        let sql = format!(
            r#"
            {}
            WHERE id = ?1
              AND revoked_at IS NULL
              AND consumed_at IS NULL
              AND expires_at > ?2
            "#,
            select_row()
        );
        self.connection
            .query_row(&sql, params![input.id, input.now], raw_row_from_row)
            .optional()
    }

    /// `findPendingConnectPairingLinkRow`.
    pub(super) fn find_pending_connect_pairing_link_row(
        &self,
        input: &FindPendingConnectPairingLinkInput,
    ) -> rusqlite::Result<Option<AuthPairingLinkRawDbRow>> {
        let sql = format!(
            r#"
            {}
            WHERE proof_key_thumbprint = ?1
              AND requires_connect_approval = 1
              AND (revoked_at IS NULL OR connect_denied = 1)
              AND consumed_at IS NULL
              AND expires_at > ?2
            ORDER BY created_at DESC, id DESC
            LIMIT 1
            "#,
            select_row()
        );
        self.connection
            .query_row(
                &sql,
                params![input.proof_key_thumbprint, input.now],
                raw_row_from_row,
            )
            .optional()
    }

    /// `recordConnectRequestClientRow`.
    pub(super) fn record_connect_request_client_row(
        &self,
        input: &RecordConnectRequestClientInput,
    ) -> rusqlite::Result<Vec<String>> {
        let client = serde_json::to_string(&input.client)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        let mut statement = self.connection.prepare(
            r#"
            UPDATE auth_pairing_links
            SET requested_client_json = ?1
            WHERE id = ?2
              AND requires_connect_approval = 1
              AND requested_client_json IS NULL
            RETURNING id AS "id"
            "#,
        )?;
        let rows = statement.query_map(params![client, input.id], |row| row.get::<_, String>(0))?;
        rows.collect()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn connection() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE auth_pairing_links (
                   id TEXT PRIMARY KEY,
                   credential TEXT NOT NULL UNIQUE,
                   method TEXT NOT NULL,
                   scopes TEXT NOT NULL,
                   subject TEXT NOT NULL,
                   label TEXT,
                   proof_key_thumbprint TEXT,
                   created_at TEXT NOT NULL,
                   expires_at TEXT NOT NULL,
                   consumed_at TEXT,
                   revoked_at TEXT,
                   requires_connect_approval INTEGER NOT NULL DEFAULT 0,
                   requested_client_json TEXT,
                   connect_denied INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE auth_connect_devices (
                   proof_key_thumbprint TEXT PRIMARY KEY,
                   client_json TEXT,
                   approved_at TEXT NOT NULL
                 );",
            )
            .unwrap();
        connection
    }

    fn create_input(id: &str, credential: &str) -> CreateAuthPairingLinkInput {
        CreateAuthPairingLinkInput {
            id: id.to_owned(),
            credential: credential.to_owned(),
            method: AuthPairingLinkMethod::OneTimeToken,
            scopes: vec!["orchestration:read".into(), "terminal:read".into()],
            subject: "subject-1".into(),
            label: Some("Main".into()),
            proof_key_thumbprint: None,
            requires_connect_approval: None,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            expires_at: "2026-01-02T00:00:00.000Z".into(),
        }
    }

    #[test]
    fn subject_prefixes_stay_under_mcp_approval_prefix() {
        assert_eq!(MCP_APPROVAL_SUBJECT_PREFIX, "mcp-approval:");
        assert_eq!(PEER_LINK_PAIRING_SUBJECT_PREFIX, "mcp-approval:peer-link:");
        assert_eq!(
            AuthPairingLinkMethod::parse("desktop-bootstrap")
                .unwrap()
                .as_str(),
            "desktop-bootstrap"
        );
        assert_eq!(
            AuthPairingLinkMethod::parse("one-time-token")
                .unwrap()
                .as_str(),
            "one-time-token"
        );
        assert!(AuthPairingLinkMethod::parse("other").is_none());
    }

    #[test]
    fn decodes_raw_rows_and_rejects_each_invalid_field() {
        let valid = AuthPairingLinkRawDbRow {
            id: "link-1".into(),
            credential: json!("secret"),
            method: json!("one-time-token"),
            scopes: json!("[\"orchestration:read\"]"),
            subject: json!("subject-1"),
            label: Value::Null,
            proof_key_thumbprint: json!("thumb-1"),
            created_at: json!("2026-01-01T00:00:00.000Z"),
            expires_at: json!("2026-01-02T00:00:00.000Z"),
            consumed_at: Value::Null,
            revoked_at: Value::Null,
            requires_connect_approval: json!(1),
            connect_approved: json!(0),
            requested_client: Value::Null,
        };
        let record = decode_auth_pairing_link_db_row(valid.clone()).unwrap();
        assert_eq!(record.method, AuthPairingLinkMethod::OneTimeToken);
        assert_eq!(record.scopes, vec!["orchestration:read"]);
        assert_eq!(record.label, None);
        assert_eq!(record.requested_client, None);
        assert_eq!(record.requires_connect_approval, 1);

        let mut with_client = valid.clone();
        with_client.requested_client = json!("{\"name\":\"phone\"}");
        assert_eq!(
            decode_auth_pairing_link_db_row(with_client)
                .unwrap()
                .requested_client,
            Some(json!({ "name": "phone" }))
        );

        let mut bad_method = valid.clone();
        bad_method.method = json!("password");
        assert!(decode_auth_pairing_link_db_row(bad_method).is_err());

        let mut bad_scopes = valid.clone();
        bad_scopes.scopes = json!("not json");
        assert!(decode_auth_pairing_link_db_row(bad_scopes).is_err());

        for refused in [
            r#"["orchestration:read","admin"]"#,
            r#"["Orchestration:read"]"#,
            r#"["orchestration:read "]"#,
            r#"[""]"#,
            r#"["orchestration:read",7]"#,
            r#"[null]"#,
            r#""orchestration:read""#,
        ] {
            let mut row = valid.clone();
            row.scopes = json!(refused);
            let cause = decode_auth_pairing_link_db_row(row).unwrap_err();
            assert!(cause.get("issue").is_some(), "{refused}");
        }

        // Older credentials still carry it.
        let mut retired_scope = valid.clone();
        retired_scope.scopes = json!(r#"["review:write"]"#);
        assert_eq!(
            decode_auth_pairing_link_db_row(retired_scope)
                .unwrap()
                .scopes,
            vec!["review:write"]
        );

        let mut no_scopes = valid.clone();
        no_scopes.scopes = json!("[]");
        assert!(
            decode_auth_pairing_link_db_row(no_scopes)
                .unwrap()
                .scopes
                .is_empty()
        );

        let mut bad_flag = valid.clone();
        bad_flag.requires_connect_approval = json!(2);
        assert!(decode_auth_pairing_link_db_row(bad_flag).is_err());

        let mut bad_id = valid.clone();
        bad_id.credential = json!(42);
        assert!(decode_auth_pairing_link_db_row(bad_id).is_err());

        let mut bad_client = valid;
        bad_client.requested_client = json!("{broken");
        assert!(decode_auth_pairing_link_db_row(bad_client).is_err());
    }

    #[test]
    fn create_list_get_and_consume_rows() {
        let connection = connection();
        let repository = make(&connection);
        repository
            .create_pairing_link_row(&create_input("link-1", "cred-1"))
            .unwrap();
        repository
            .create_pairing_link_row(&create_input("link-2", "cred-2"))
            .unwrap();

        let active = repository
            .list_active_pairing_link_rows(&ListActiveAuthPairingLinksInput {
                now: "2026-01-01T12:00:00.000Z".into(),
            })
            .unwrap();
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].id, "link-2");
        assert_eq!(active[0].method, json!("one-time-token"));

        let by_credential = repository
            .get_pairing_link_row_by_credential(&GetAuthPairingLinkByCredentialInput {
                credential: "cred-1".into(),
            })
            .unwrap()
            .unwrap();
        assert_eq!(by_credential.id, "link-1");

        let expired = repository
            .list_active_pairing_link_rows(&ListActiveAuthPairingLinksInput {
                now: "2026-01-03T00:00:00.000Z".into(),
            })
            .unwrap();
        assert!(expired.is_empty());

        let consumed = repository
            .consume_available_pairing_link_row(&ConsumeAuthPairingLinkInput {
                credential: "cred-1".into(),
                proof_key_thumbprint: None,
                requested_scopes: Some(vec!["terminal:read".into()]),
                required_scopes: Some(vec!["terminal:read".into()]),
                allowed_subject: None,
                consumed_at: "2026-01-01T12:00:00.000Z".into(),
                now: "2026-01-01T12:00:00.000Z".into(),
            })
            .unwrap()
            .unwrap();
        assert_eq!(consumed.consumed_at, json!("2026-01-01T12:00:00.000Z"));
        assert!(
            repository
                .consume_available_pairing_link_row(&ConsumeAuthPairingLinkInput {
                    credential: "cred-1".into(),
                    proof_key_thumbprint: None,
                    requested_scopes: None,
                    required_scopes: None,
                    allowed_subject: None,
                    consumed_at: "2026-01-01T12:01:00.000Z".into(),
                    now: "2026-01-01T12:01:00.000Z".into(),
                })
                .unwrap()
                .is_none()
        );
        let active_now = repository
            .list_active_pairing_link_rows(&ListActiveAuthPairingLinksInput {
                now: "2026-01-01T12:01:00.000Z".into(),
            })
            .unwrap();
        assert_eq!(active_now.len(), 1);
        assert_eq!(active_now[0].id, "link-2");
    }

    #[test]
    fn consume_requires_requested_and_required_scopes_and_subject_rules() {
        let connection = connection();
        let repository = make(&connection);
        let mut input = create_input("link-1", "cred-1");
        input.subject = "mcp-approval:connect".into();
        input.scopes = vec!["terminal:read".into()];
        repository.create_pairing_link_row(&input).unwrap();

        let consume = |allowed_subject: Option<&str>,
                       requested: Option<Vec<String>>,
                       required: Option<Vec<String>>| {
            repository.consume_available_pairing_link_row(&ConsumeAuthPairingLinkInput {
                credential: "cred-1".into(),
                proof_key_thumbprint: None,
                requested_scopes: requested,
                required_scopes: required,
                allowed_subject: allowed_subject.map(str::to_owned),
                consumed_at: "2026-01-01T12:00:00.000Z".into(),
                now: "2026-01-01T12:00:00.000Z".into(),
            })
        };
        assert!(
            consume(Some("other-subject"), None, None)
                .unwrap()
                .is_none()
        );
        assert!(
            consume(None, Some(vec!["orchestration:read".into()]), None)
                .unwrap()
                .is_none()
        );
        assert!(
            consume(
                Some("mcp-approval:connect"),
                Some(vec!["terminal:read".into()]),
                Some(vec!["terminal:read".into()])
            )
            .unwrap()
            .is_some()
        );
    }

    #[test]
    fn connect_approval_requires_trusted_device_and_revoke_marks_denied() {
        let connection = connection();
        let repository = make(&connection);
        let mut input = create_input("link-1", "cred-1");
        input.proof_key_thumbprint = Some("thumb-1".into());
        input.requires_connect_approval = Some(true);
        repository.create_pairing_link_row(&input).unwrap();
        let consume = || {
            repository.consume_available_pairing_link_row(&ConsumeAuthPairingLinkInput {
                credential: "cred-1".into(),
                proof_key_thumbprint: Some("thumb-1".into()),
                requested_scopes: None,
                required_scopes: None,
                allowed_subject: None,
                consumed_at: "2026-01-01T12:00:00.000Z".into(),
                now: "2026-01-01T12:00:00.000Z".into(),
            })
        };
        assert!(consume().unwrap().is_none());
        connection
            .execute(
                "INSERT INTO auth_connect_devices (proof_key_thumbprint, client_json, approved_at) VALUES ('thumb-1', NULL, '2026-01-01T00:00:00.000Z')",
                [],
            )
            .unwrap();
        let pending = repository
            .find_pending_connect_pairing_link_row(&FindPendingConnectPairingLinkInput {
                proof_key_thumbprint: "thumb-1".into(),
                now: "2026-01-01T12:00:00.000Z".into(),
            })
            .unwrap()
            .unwrap();
        assert_eq!(pending.connect_approved, json!(1));

        let revoked = repository
            .revoke_pairing_link_row(&RevokeAuthPairingLinkInput {
                id: "link-1".into(),
                revoked_at: "2026-01-01T12:00:00.000Z".into(),
            })
            .unwrap();
        assert!(revoked.is_empty());

        let mut second = create_input("link-2", "cred-2");
        second.proof_key_thumbprint = Some("thumb-2".into());
        second.requires_connect_approval = Some(true);
        repository.create_pairing_link_row(&second).unwrap();
        let revoked = repository
            .revoke_pairing_link_row(&RevokeAuthPairingLinkInput {
                id: "link-2".into(),
                revoked_at: "2026-01-01T12:00:00.000Z".into(),
            })
            .unwrap();
        assert_eq!(revoked, vec!["link-2"]);
        let denied = repository
            .find_pending_connect_pairing_link_row(&FindPendingConnectPairingLinkInput {
                proof_key_thumbprint: "thumb-2".into(),
                now: "2026-01-01T12:00:00.000Z".into(),
            })
            .unwrap()
            .unwrap();
        assert_eq!(denied.revoked_at, json!("2026-01-01T12:00:00.000Z"));
    }

    #[test]
    fn active_lookup_by_id_and_record_connect_request_client_keep_first_description() {
        let connection = connection();
        let repository = make(&connection);
        let mut input = create_input("link-1", "cred-1");
        input.requires_connect_approval = Some(true);
        repository.create_pairing_link_row(&input).unwrap();
        assert!(
            repository
                .get_active_pairing_link_row_by_id(&GetActiveAuthPairingLinkByIdInput {
                    id: "link-1".into(),
                    now: "2026-01-01T12:00:00.000Z".into(),
                })
                .unwrap()
                .is_some()
        );
        assert!(
            repository
                .get_active_pairing_link_row_by_id(&GetActiveAuthPairingLinkByIdInput {
                    id: "link-1".into(),
                    now: "2026-01-03T00:00:00.000Z".into(),
                })
                .unwrap()
                .is_none()
        );

        let recorded = repository
            .record_connect_request_client_row(&RecordConnectRequestClientInput {
                id: "link-1".into(),
                client: json!({ "name": "phone" }),
            })
            .unwrap();
        assert_eq!(recorded, vec!["link-1"]);
        let second = repository
            .record_connect_request_client_row(&RecordConnectRequestClientInput {
                id: "link-1".into(),
                client: json!({ "name": "tablet" }),
            })
            .unwrap();
        assert!(second.is_empty());
        let stored = repository
            .get_pairing_link_row_by_credential(&GetAuthPairingLinkByCredentialInput {
                credential: "cred-1".into(),
            })
            .unwrap()
            .unwrap();
        let decoded = decode_auth_pairing_link_db_row(stored).unwrap();
        assert_eq!(decoded.requested_client, Some(json!({ "name": "phone" })));
    }

    #[test]
    fn decode_optional_row_and_error_mapper_attach_correlation() {
        let row = AuthPairingLinkRawDbRow {
            id: "link-1".into(),
            credential: json!(null),
            method: json!("one-time-token"),
            scopes: json!("[]"),
            subject: json!("s"),
            label: Value::Null,
            proof_key_thumbprint: Value::Null,
            created_at: json!("t"),
            expires_at: json!("t"),
            consumed_at: Value::Null,
            revoked_at: Value::Null,
            requires_connect_approval: json!(0),
            connect_approved: json!(0),
            requested_client: Value::Null,
        };
        let error = decode_optional_row(
            "AuthPairingLinkRepository.getActiveById:decodeRow",
            Some(row),
        )
        .unwrap_err();
        let decode = error.downcast_ref::<PersistenceDecodeError>().unwrap();
        assert_eq!(
            decode.operation,
            "AuthPairingLinkRepository.getActiveById:decodeRow"
        );
        assert_eq!(
            decode
                .correlation
                .as_ref()
                .and_then(|correlation| correlation.pairing_link_id.as_deref()),
            Some("link-1")
        );
        assert_eq!(decode_optional_row("op", None).unwrap(), None);

        let sql_error = to_persistence_sql_or_decode_error(
            "AuthPairingLinkRepository.create:query",
            "AuthPairingLinkRepository.create:encodeRequest",
            Some(PersistenceErrorCorrelation {
                session_id: None,
                current_session_id: None,
                pairing_link_id: Some("link-1".into()),
                thread_id: None,
            }),
            json!("db went away"),
        );
        let sql = sql_error.downcast_ref::<PersistenceSqlError>().unwrap();
        assert_eq!(sql.operation, "AuthPairingLinkRepository.create:query");
        assert_eq!(sql.cause, Some(json!("db went away")));
        assert_eq!(
            sql.correlation
                .as_ref()
                .and_then(|correlation| correlation.pairing_link_id.as_deref()),
            Some("link-1")
        );
    }

    #[test]
    fn sql_errors_propagate_from_raw_builders() {
        let connection = Connection::open_in_memory().unwrap();
        let repository = make(&connection);
        let error = repository
            .list_active_pairing_link_rows(&ListActiveAuthPairingLinksInput {
                now: "2026-01-01T00:00:00.000Z".into(),
            })
            .unwrap_err();
        assert!(matches!(error, rusqlite::Error::SqliteFailure(_, _)));
    }
}
