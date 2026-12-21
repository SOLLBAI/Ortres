#![allow(dead_code)]

//! Port of `apps/server/src/persistence/AuthPairingLinks.ts` lines 453–639 (part 2 of 2).
//!
//! Declarations: `getActiveById`, `findPendingConnect`,
//! `recordConnectRequestClient`, `revokeUnspentByProofKeyRows`,
//! `revokeUnspentByProofKey`, `create`, `consumeAvailable`, `listActive`,
//! `revoke`, `getByCredential`, `layer`. Part 1 (`mod.rs`, #2237) holds the
//! shared records/inputs/row SQL/decode helpers; this part wires the service
//! methods over them with the same operation strings and error mapping.

use rusqlite::params;

use super::{
    AuthPairingLinkRawDbRow, AuthPairingLinkRecord, ConsumeAuthPairingLinkInput,
    CreateAuthPairingLinkInput, FindPendingConnectPairingLinkInput,
    GetActiveAuthPairingLinkByIdInput, GetAuthPairingLinkByCredentialInput,
    ListActiveAuthPairingLinksInput, RecordConnectRequestClientInput, RevokeAuthPairingLinkInput,
    RevokeUnspentByProofKeyInput, decode_auth_pairing_link_db_row, decode_optional_row,
    to_persistence_sql_or_decode_error,
};
use crate::errors::{
    AuthPairingLinkRepositoryError, PersistenceDecodeError, PersistenceErrorCorrelation,
};

fn decode_row(
    operation: &str,
    row: AuthPairingLinkRawDbRow,
) -> Result<AuthPairingLinkRecord, AuthPairingLinkRepositoryError> {
    let pairing_link_id = row.id.clone();
    decode_auth_pairing_link_db_row(row).map_err(|cause| {
        Box::new(PersistenceDecodeError::from_schema_error(
            operation,
            cause,
            Some(PersistenceErrorCorrelation {
                session_id: None,
                current_session_id: None,
                pairing_link_id: Some(pairing_link_id),
                thread_id: None,
            }),
        )) as AuthPairingLinkRepositoryError
    })
}

/// `getActiveById` over the part-1 row method (read-only query in TS).
pub fn get_active_by_id(
    repository: &super::AuthPairingLinkRepository<'_>,
    input: &GetActiveAuthPairingLinkByIdInput,
) -> Result<Option<AuthPairingLinkRecord>, AuthPairingLinkRepositoryError> {
    let row = repository
        .get_active_pairing_link_row_by_id(input)
        .map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthPairingLinkRepository.getActiveById:query",
                "AuthPairingLinkRepository.getActiveById:decodeRow",
                Some(PersistenceErrorCorrelation {
                    session_id: None,
                    current_session_id: None,
                    pairing_link_id: Some(input.id.clone()),
                    thread_id: None,
                }),
                serde_json::json!({ "message": cause.to_string() }),
            )
        })?;
    decode_optional_row("AuthPairingLinkRepository.getActiveById:decodeRow", row)
}

/// `findPendingConnect`.
pub fn find_pending_connect(
    repository: &super::AuthPairingLinkRepository<'_>,
    input: &FindPendingConnectPairingLinkInput,
) -> Result<Option<AuthPairingLinkRecord>, AuthPairingLinkRepositoryError> {
    let row = repository
        .find_pending_connect_pairing_link_row(input)
        .map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthPairingLinkRepository.findPendingConnect:query",
                "AuthPairingLinkRepository.findPendingConnect:decodeRow",
                None,
                serde_json::json!({ "message": cause.to_string() }),
            )
        })?;
    decode_optional_row(
        "AuthPairingLinkRepository.findPendingConnect:decodeRow",
        row,
    )
}

/// `recordConnectRequestClient`: true when a pending link recorded the client.
pub fn record_connect_request_client(
    repository: &super::AuthPairingLinkRepository<'_>,
    input: &RecordConnectRequestClientInput,
) -> Result<bool, AuthPairingLinkRepositoryError> {
    let rows = repository
        .record_connect_request_client_row(input)
        .map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthPairingLinkRepository.recordConnectRequestClient:query",
                "AuthPairingLinkRepository.recordConnectRequestClient:encodeRequest",
                Some(PersistenceErrorCorrelation {
                    session_id: None,
                    current_session_id: None,
                    pairing_link_id: Some(input.id.clone()),
                    thread_id: None,
                }),
                serde_json::json!({ "message": cause.to_string() }),
            )
        })?;
    Ok(!rows.is_empty())
}

/// `revokeUnspentByProofKeyRows` SQL (lines 491–511, verbatim).
pub const REVOKE_UNSPENT_BY_PROOF_KEY_ROWS_SQL: &str = r#"
        -- Only Ortres Connect mints bind a proof key, so bound links are that key's connect credentials.
        UPDATE auth_pairing_links
        SET revoked_at = ?1
        WHERE revoked_at IS NULL
          AND consumed_at IS NULL
          AND (
            (
              proof_key_thumbprint IS NOT NULL
              AND (?2 IS NULL OR proof_key_thumbprint = ?2)
              AND proof_key_thumbprint IS NOT ?3
            )
            OR (proof_key_thumbprint IS NULL AND ?4 = 1)
          )
        RETURNING id AS "id"
      "#;

/// `revokeUnspentByProofKey` (lines 513–524).
pub fn revoke_unspent_by_proof_key(
    repository: &super::AuthPairingLinkRepository<'_>,
    input: &RevokeUnspentByProofKeyInput,
) -> Result<Vec<String>, AuthPairingLinkRepositoryError> {
    let connection = repository.connection();
    let mut statement = connection
        .prepare(REVOKE_UNSPENT_BY_PROOF_KEY_ROWS_SQL)
        .map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthPairingLinkRepository.revokeUnspentByProofKey:query",
                "AuthPairingLinkRepository.revokeUnspentByProofKey:decodeRows",
                None,
                serde_json::json!({ "message": cause.to_string() }),
            )
        })?;
    let rows = statement
        .query_map(
            params![
                input.revoked_at,
                input.proof_key_thumbprint,
                input.keep_proof_key_thumbprint,
                if input.include_unbound { 1 } else { 0 },
            ],
            |row| row.get::<_, String>(0),
        )
        .map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthPairingLinkRepository.revokeUnspentByProofKey:query",
                "AuthPairingLinkRepository.revokeUnspentByProofKey:decodeRows",
                None,
                serde_json::json!({ "message": cause.to_string() }),
            )
        })?;
    let mut ids = Vec::new();
    for row in rows {
        ids.push(row.map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthPairingLinkRepository.revokeUnspentByProofKey:query",
                "AuthPairingLinkRepository.revokeUnspentByProofKey:decodeRows",
                None,
                serde_json::json!({ "message": cause.to_string() }),
            )
        })?);
    }
    Ok(ids)
}

/// `create` (lines 526–535).
pub fn create(
    repository: &super::AuthPairingLinkRepository<'_>,
    input: &CreateAuthPairingLinkInput,
) -> Result<(), AuthPairingLinkRepositoryError> {
    repository.create_pairing_link_row(input).map_err(|cause| {
        to_persistence_sql_or_decode_error(
            "AuthPairingLinkRepository.create:query",
            "AuthPairingLinkRepository.create:encodeRequest",
            Some(PersistenceErrorCorrelation {
                session_id: None,
                current_session_id: None,
                pairing_link_id: Some(input.id.clone()),
                thread_id: None,
            }),
            serde_json::json!({ "message": cause.to_string() }),
        )
    })
}

/// `consumeAvailable` (lines 537–561).
pub fn consume_available(
    repository: &super::AuthPairingLinkRepository<'_>,
    input: &ConsumeAuthPairingLinkInput,
) -> Result<Option<AuthPairingLinkRecord>, AuthPairingLinkRepositoryError> {
    let row = repository
        .consume_available_pairing_link_row(input)
        .map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthPairingLinkRepository.consumeAvailable:query",
                "AuthPairingLinkRepository.consumeAvailable:decodeRow",
                None,
                serde_json::json!({ "message": cause.to_string() }),
            )
        })?;
    match row {
        None => Ok(None),
        Some(row) => {
            decode_row("AuthPairingLinkRepository.consumeAvailable:decodeRow", row).map(Some)
        }
    }
}

/// `listActive` (lines 563–585).
pub fn list_active(
    repository: &super::AuthPairingLinkRepository<'_>,
    input: &ListActiveAuthPairingLinksInput,
) -> Result<Vec<AuthPairingLinkRecord>, AuthPairingLinkRepositoryError> {
    let rows = repository
        .list_active_pairing_link_rows(input)
        .map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthPairingLinkRepository.listActive:query",
                "AuthPairingLinkRepository.listActive:decodeRows",
                None,
                serde_json::json!({ "message": cause.to_string() }),
            )
        })?;
    rows.into_iter()
        .map(|row| decode_row("AuthPairingLinkRepository.listActive:decodeRows", row))
        .collect()
}

/// `revoke` (lines 587–597).
pub fn revoke(
    repository: &super::AuthPairingLinkRepository<'_>,
    input: &RevokeAuthPairingLinkInput,
) -> Result<bool, AuthPairingLinkRepositoryError> {
    let rows = repository.revoke_pairing_link_row(input).map_err(|cause| {
        to_persistence_sql_or_decode_error(
            "AuthPairingLinkRepository.revoke:query",
            "AuthPairingLinkRepository.revoke:decodeRows",
            Some(PersistenceErrorCorrelation {
                session_id: None,
                current_session_id: None,
                pairing_link_id: Some(input.id.clone()),
                thread_id: None,
            }),
            serde_json::json!({ "message": cause.to_string() }),
        )
    })?;
    Ok(!rows.is_empty())
}

/// `getByCredential` (lines 599–624).
pub fn get_by_credential(
    repository: &super::AuthPairingLinkRepository<'_>,
    input: &GetAuthPairingLinkByCredentialInput,
) -> Result<Option<AuthPairingLinkRecord>, AuthPairingLinkRepositoryError> {
    let row = repository
        .get_pairing_link_row_by_credential(input)
        .map_err(|cause| {
            to_persistence_sql_or_decode_error(
                "AuthPairingLinkRepository.getByCredential:query",
                "AuthPairingLinkRepository.getByCredential:decodeRow",
                None,
                serde_json::json!({ "message": cause.to_string() }),
            )
        })?;
    match row {
        None => Ok(None),
        Some(row) => {
            decode_row("AuthPairingLinkRepository.getByCredential:decodeRow", row).map(Some)
        }
    }
}

/// The service returned by `make` (`layer`/`Layer.effect` equivalent).
pub struct AuthPairingLinkService<'a> {
    repository: &'a super::AuthPairingLinkRepository<'a>,
}

/// `make` (lines 626–637) + `layer` (line 639) equivalents.
pub fn make<'a>(
    repository: &'a super::AuthPairingLinkRepository<'a>,
) -> AuthPairingLinkService<'a> {
    AuthPairingLinkService { repository }
}

pub fn layer<'a>(
    repository: &'a super::AuthPairingLinkRepository<'a>,
) -> AuthPairingLinkService<'a> {
    make(repository)
}

impl AuthPairingLinkService<'_> {
    pub fn get_active_by_id(
        &self,
        input: &GetActiveAuthPairingLinkByIdInput,
    ) -> Result<Option<AuthPairingLinkRecord>, AuthPairingLinkRepositoryError> {
        get_active_by_id(self.repository, input)
    }

    pub fn find_pending_connect(
        &self,
        input: &FindPendingConnectPairingLinkInput,
    ) -> Result<Option<AuthPairingLinkRecord>, AuthPairingLinkRepositoryError> {
        find_pending_connect(self.repository, input)
    }

    pub fn record_connect_request_client(
        &self,
        input: &RecordConnectRequestClientInput,
    ) -> Result<bool, AuthPairingLinkRepositoryError> {
        record_connect_request_client(self.repository, input)
    }

    pub fn revoke_unspent_by_proof_key(
        &self,
        input: &RevokeUnspentByProofKeyInput,
    ) -> Result<Vec<String>, AuthPairingLinkRepositoryError> {
        revoke_unspent_by_proof_key(self.repository, input)
    }

    pub fn create(
        &self,
        input: &CreateAuthPairingLinkInput,
    ) -> Result<(), AuthPairingLinkRepositoryError> {
        create(self.repository, input)
    }

    pub fn consume_available(
        &self,
        input: &ConsumeAuthPairingLinkInput,
    ) -> Result<Option<AuthPairingLinkRecord>, AuthPairingLinkRepositoryError> {
        consume_available(self.repository, input)
    }

    pub fn list_active(
        &self,
        input: &ListActiveAuthPairingLinksInput,
    ) -> Result<Vec<AuthPairingLinkRecord>, AuthPairingLinkRepositoryError> {
        list_active(self.repository, input)
    }

    pub fn revoke(
        &self,
        input: &RevokeAuthPairingLinkInput,
    ) -> Result<bool, AuthPairingLinkRepositoryError> {
        revoke(self.repository, input)
    }

    pub fn get_by_credential(
        &self,
        input: &GetAuthPairingLinkByCredentialInput,
    ) -> Result<Option<AuthPairingLinkRecord>, AuthPairingLinkRepositoryError> {
        get_by_credential(self.repository, input)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::make as make_repository;
    use super::*;
    use rusqlite::Connection;
    use serde_json::json;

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
            method: super::super::AuthPairingLinkMethod::OneTimeToken,
            scopes: vec!["orchestration:read".into()],
            subject: "subject-1".into(),
            label: Some("Main".into()),
            proof_key_thumbprint: None,
            requires_connect_approval: None,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            expires_at: "2026-01-02T00:00:00.000Z".into(),
        }
    }

    // TS branch cases (no TS test exists): service round-trips over part-1 rows
    #[test]
    fn create_get_active_and_by_credential_round_trip() {
        let connection = connection();
        let repository = make_repository(&connection);
        let service = layer(&repository);
        service
            .create(&create_input("link-1", "secret-1"))
            .expect("create");

        let active = service
            .get_active_by_id(&GetActiveAuthPairingLinkByIdInput {
                id: "link-1".to_string(),
                now: "2026-01-01T12:00:00.000Z".to_string(),
            })
            .expect("active")
            .expect("record");
        assert_eq!(active.id, "link-1");
        assert_eq!(active.credential, "secret-1");

        let expired = service
            .get_active_by_id(&GetActiveAuthPairingLinkByIdInput {
                id: "link-1".to_string(),
                now: "2027-01-01T00:00:00.000Z".to_string(),
            })
            .expect("query");
        assert_eq!(expired, None);

        let by_credential = service
            .get_by_credential(&GetAuthPairingLinkByCredentialInput {
                credential: "secret-1".to_string(),
            })
            .expect("by credential")
            .expect("record");
        assert_eq!(by_credential.id, "link-1");
        assert_eq!(
            service
                .get_by_credential(&GetAuthPairingLinkByCredentialInput {
                    credential: "missing".to_string(),
                })
                .expect("query"),
            None
        );
    }

    #[test]
    fn consume_list_and_revoke_round_trip() {
        let connection = connection();
        let repository = make_repository(&connection);
        let service = layer(&repository);
        service
            .create(&create_input("link-1", "secret-1"))
            .expect("create");
        service
            .create(&create_input("link-2", "secret-2"))
            .expect("create");

        let listed = service
            .list_active(&ListActiveAuthPairingLinksInput {
                now: "2026-01-01T12:00:00.000Z".to_string(),
            })
            .expect("list");
        assert_eq!(listed.len(), 2);

        let consumed = service
            .consume_available(&ConsumeAuthPairingLinkInput {
                credential: "secret-1".to_string(),
                proof_key_thumbprint: None,
                requested_scopes: None,
                required_scopes: None,
                allowed_subject: None,
                consumed_at: "2026-01-01T13:00:00.000Z".to_string(),
                now: "2026-01-01T13:00:00.000Z".to_string(),
            })
            .expect("consume")
            .expect("record");
        assert_eq!(consumed.id, "link-1");
        assert_eq!(
            service
                .consume_available(&ConsumeAuthPairingLinkInput {
                    credential: "secret-1".to_string(),
                    proof_key_thumbprint: None,
                    requested_scopes: None,
                    required_scopes: None,
                    allowed_subject: None,
                    consumed_at: "2026-01-01T14:00:00.000Z".to_string(),
                    now: "2026-01-01T14:00:00.000Z".to_string(),
                })
                .expect("consume again"),
            None
        );

        assert!(
            service
                .revoke(&RevokeAuthPairingLinkInput {
                    id: "link-2".to_string(),
                    revoked_at: "2026-01-01T15:00:00.000Z".to_string(),
                })
                .expect("revoke")
        );
        assert!(
            !service
                .revoke(&RevokeAuthPairingLinkInput {
                    id: "link-2".to_string(),
                    revoked_at: "2026-01-01T16:00:00.000Z".to_string(),
                })
                .expect("revoke again")
        );
    }

    #[test]
    fn revoke_unspent_by_proof_key_scopes_to_bound_links() {
        let connection = connection();
        let repository = make_repository(&connection);
        let service = layer(&repository);
        let mut bound = create_input("link-bound", "secret-bound");
        bound.proof_key_thumbprint = Some("thumb-1".to_string());
        let mut kept = create_input("link-kept", "secret-kept");
        kept.proof_key_thumbprint = Some("thumb-keep".to_string());
        service
            .create(&create_input("link-unbound", "secret-unbound"))
            .expect("create");
        service.create(&bound).expect("create");
        service.create(&kept).expect("create");

        let revoked = service
            .revoke_unspent_by_proof_key(&RevokeUnspentByProofKeyInput {
                proof_key_thumbprint: Some("thumb-1".to_string()),
                keep_proof_key_thumbprint: Some("thumb-keep".to_string()),
                include_unbound: false,
                revoked_at: "2026-01-01T12:00:00.000Z".to_string(),
            })
            .expect("revoke");
        assert_eq!(revoked, ["link-bound"]);
        assert!(REVOKE_UNSPENT_BY_PROOF_KEY_ROWS_SQL.contains("UPDATE auth_pairing_links"));
        assert!(REVOKE_UNSPENT_BY_PROOF_KEY_ROWS_SQL.contains("RETURNING id"));
    }

    #[test]
    fn pending_connect_round_trips_through_record_client() {
        let connection = connection();
        let repository = make_repository(&connection);
        let service = layer(&repository);
        let mut pending = create_input("link-pending", "secret-pending");
        pending.proof_key_thumbprint = Some("thumb-9".to_string());
        pending.requires_connect_approval = Some(true);
        service.create(&pending).expect("create");

        let found = service
            .find_pending_connect(&FindPendingConnectPairingLinkInput {
                proof_key_thumbprint: "thumb-9".to_string(),
                now: "2026-01-01T12:00:00.000Z".to_string(),
            })
            .expect("find")
            .expect("record");
        assert_eq!(found.id, "link-pending");

        assert!(
            service
                .record_connect_request_client(&RecordConnectRequestClientInput {
                    id: "link-pending".to_string(),
                    client: json!({ "name": "phone" }),
                })
                .expect("record")
        );
        // Second record finds requested_client_json already set.
        assert!(
            !service
                .record_connect_request_client(&RecordConnectRequestClientInput {
                    id: "link-pending".to_string(),
                    client: json!({ "name": "phone" }),
                })
                .expect("record again")
        );
    }
}
