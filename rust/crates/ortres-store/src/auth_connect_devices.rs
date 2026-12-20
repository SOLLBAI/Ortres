#![allow(dead_code)]

//! Port of `apps/server/src/persistence/AuthConnectDevices.ts`.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::errors::{AuthPairingLinkRepositoryError, PersistenceSqlError};

#[derive(Debug, Clone, PartialEq)]
pub struct AuthConnectDeviceRecord {
    pub proof_key_thumbprint: String,
    pub client: Option<Value>,
    pub approved_at: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrustInput {
    pub proof_key_thumbprint: String,
    pub client: Option<Value>,
    pub approved_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbprintInput {
    pub proof_key_thumbprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveAllExceptInput {
    pub keep_proof_key_thumbprint: Option<String>,
}

fn sql_error(
    operation: &str,
) -> impl FnOnce(Box<dyn std::error::Error + Send + Sync>) -> AuthPairingLinkRepositoryError {
    move |cause| {
        Box::new(PersistenceSqlError {
            operation: operation.to_owned(),
            detail: None,
            correlation: None,
            cause: Some(Value::String(cause.to_string())),
        })
    }
}

/// `AuthConnectDeviceRepository`.
pub struct AuthConnectDeviceRepository<'a> {
    connection: &'a Connection,
}

impl<'a> AuthConnectDeviceRepository<'a> {
    pub fn new(connection: &'a Connection) -> Self {
        Self { connection }
    }

    /// Adds the key, or refreshes how an already trusted key describes itself.
    pub fn trust(&self, input: &TrustInput) -> Result<(), AuthPairingLinkRepositoryError> {
        let operation = "AuthConnectDeviceRepository.trust";
        let client_json = input
            .client
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| sql_error(operation)(Box::new(error)))?;
        self.connection
            .execute(
                "INSERT INTO auth_connect_devices (proof_key_thumbprint, client_json, approved_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (proof_key_thumbprint) DO UPDATE
                   SET client_json = COALESCE(excluded.client_json, auth_connect_devices.client_json)",
                params![input.proof_key_thumbprint, client_json, input.approved_at],
            )
            .map_err(|error| sql_error(operation)(Box::new(error)))?;
        Ok(())
    }

    /// `isTrusted`.
    pub fn is_trusted(
        &self,
        proof_key_thumbprint: &str,
    ) -> Result<bool, AuthPairingLinkRepositoryError> {
        let operation = "AuthConnectDeviceRepository.isTrusted";
        let found: Option<String> = self
            .connection
            .query_row(
                "SELECT proof_key_thumbprint FROM auth_connect_devices WHERE proof_key_thumbprint = ?1",
                params![proof_key_thumbprint],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| sql_error(operation)(Box::new(error)))?;
        Ok(found.is_some())
    }

    /// `list`.
    pub fn list(&self) -> Result<Vec<AuthConnectDeviceRecord>, AuthPairingLinkRepositoryError> {
        let operation = "AuthConnectDeviceRepository.list";
        let mut statement = self
            .connection
            .prepare(
                "SELECT proof_key_thumbprint AS \"proofKeyThumbprint\", client_json AS \"client\", approved_at AS \"approvedAt\"
                 FROM auth_connect_devices
                 ORDER BY approved_at DESC, proof_key_thumbprint",
            )
            .map_err(|error| sql_error(operation)(Box::new(error)))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| sql_error(operation)(Box::new(error)))?;
        let mut records = Vec::new();
        for row in rows {
            let (proof_key_thumbprint, client_json, approved_at) =
                row.map_err(|error| sql_error(operation)(Box::new(error)))?;
            let client = match client_json {
                Some(raw) => Some(
                    serde_json::from_str::<Value>(&raw)
                        .map_err(|error| sql_error(operation)(Box::new(error)))?,
                ),
                None => None,
            };
            records.push(AuthConnectDeviceRecord {
                proof_key_thumbprint,
                client,
                approved_at,
            });
        }
        Ok(records)
    }

    /// `remove`.
    pub fn remove(
        &self,
        proof_key_thumbprint: &str,
    ) -> Result<bool, AuthPairingLinkRepositoryError> {
        let operation = "AuthConnectDeviceRepository.remove";
        let removed: Option<String> = self
            .connection
            .query_row(
                "DELETE FROM auth_connect_devices
                 WHERE proof_key_thumbprint = ?1
                 RETURNING proof_key_thumbprint AS \"proofKeyThumbprint\"",
                params![proof_key_thumbprint],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| sql_error(operation)(Box::new(error)))?;
        Ok(removed.is_some())
    }

    /// `removeAllExcept`.
    pub fn remove_all_except(
        &self,
        keep_proof_key_thumbprint: Option<&str>,
    ) -> Result<usize, AuthPairingLinkRepositoryError> {
        let operation = "AuthConnectDeviceRepository.removeAllExcept";
        let mut statement = self
            .connection
            .prepare(
                "DELETE FROM auth_connect_devices
                 WHERE proof_key_thumbprint IS NOT ?1
                 RETURNING proof_key_thumbprint AS \"proofKeyThumbprint\"",
            )
            .map_err(|error| sql_error(operation)(Box::new(error)))?;
        let rows = statement
            .query_map(params![keep_proof_key_thumbprint], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|error| sql_error(operation)(Box::new(error)))?;
        let mut count = 0usize;
        for row in rows {
            row.map_err(|error| sql_error(operation)(Box::new(error)))?;
            count += 1;
        }
        Ok(count)
    }
}

/// `make` returns the repository bound to a connection.
pub fn make(connection: &Connection) -> AuthConnectDeviceRepository<'_> {
    AuthConnectDeviceRepository::new(connection)
}

/// `layer` binds the repository to the connection the caller provides.
pub fn layer(connection: &Connection) -> AuthConnectDeviceRepository<'_> {
    make(connection)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn connection() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE auth_connect_devices (
                   proof_key_thumbprint TEXT PRIMARY KEY,
                   client_json TEXT,
                   approved_at TEXT NOT NULL
                 )",
            )
            .unwrap();
        connection
    }

    #[test]
    fn trust_inserts_and_refreshes_only_client_description() {
        let connection = connection();
        let repository = make(&connection);
        let client = Some(json!({ "name": "phone" }));
        repository
            .trust(&TrustInput {
                proof_key_thumbprint: "key-1".into(),
                client: client.clone(),
                approved_at: "2026-01-01T00:00:00.000Z".into(),
            })
            .unwrap();
        assert!(repository.is_trusted("key-1").unwrap());
        assert!(!repository.is_trusted("key-2").unwrap());

        repository
            .trust(&TrustInput {
                proof_key_thumbprint: "key-1".into(),
                client: Some(json!({ "name": "laptop" })),
                approved_at: "2026-01-02T00:00:00.000Z".into(),
            })
            .unwrap();
        let listed = repository.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].client, Some(json!({ "name": "laptop" })));
        assert_eq!(listed[0].approved_at, "2026-01-01T00:00:00.000Z");

        repository
            .trust(&TrustInput {
                proof_key_thumbprint: "key-1".into(),
                client: None,
                approved_at: "2026-01-03T00:00:00.000Z".into(),
            })
            .unwrap();
        assert_eq!(
            repository.list().unwrap()[0].client,
            Some(json!({ "name": "laptop" }))
        );
    }

    #[test]
    fn list_orders_by_approved_at_desc_then_thumbprint() {
        let connection = connection();
        let repository = make(&connection);
        for (thumbprint, approved_at) in [
            ("key-b", "2026-01-01T00:00:00.000Z"),
            ("key-a", "2026-01-02T00:00:00.000Z"),
            ("key-c", "2026-01-01T00:00:00.000Z"),
        ] {
            repository
                .trust(&TrustInput {
                    proof_key_thumbprint: thumbprint.into(),
                    client: None,
                    approved_at: approved_at.into(),
                })
                .unwrap();
        }
        let thumbprints: Vec<String> = repository
            .list()
            .unwrap()
            .into_iter()
            .map(|record| record.proof_key_thumbprint)
            .collect();
        assert_eq!(thumbprints, vec!["key-a", "key-b", "key-c"]);
        assert_eq!(repository.list().unwrap()[0].client, None);
    }

    #[test]
    fn remove_reports_whether_a_key_existed() {
        let connection = connection();
        let repository = make(&connection);
        repository
            .trust(&TrustInput {
                proof_key_thumbprint: "key-1".into(),
                client: None,
                approved_at: "2026-01-01T00:00:00.000Z".into(),
            })
            .unwrap();
        assert!(repository.remove("key-1").unwrap());
        assert!(!repository.remove("key-1").unwrap());
        assert!(!repository.is_trusted("key-1").unwrap());
    }

    #[test]
    fn remove_all_except_keeps_only_the_named_thumbprint() {
        let connection = connection();
        let repository = make(&connection);
        for thumbprint in ["key-1", "key-2", "key-3"] {
            repository
                .trust(&TrustInput {
                    proof_key_thumbprint: thumbprint.into(),
                    client: None,
                    approved_at: "2026-01-01T00:00:00.000Z".into(),
                })
                .unwrap();
        }
        assert_eq!(repository.remove_all_except(Some("key-2")).unwrap(), 2);
        assert!(repository.is_trusted("key-2").unwrap());
        assert!(!repository.is_trusted("key-1").unwrap());

        repository
            .trust(&TrustInput {
                proof_key_thumbprint: "key-4".into(),
                client: None,
                approved_at: "2026-01-01T00:00:00.000Z".into(),
            })
            .unwrap();
        assert_eq!(repository.remove_all_except(None).unwrap(), 2);
        assert!(!repository.is_trusted("key-2").unwrap());
        assert!(repository.list().unwrap().is_empty());
    }

    #[test]
    fn sql_failures_map_to_the_operation_scoped_error() {
        let connection = Connection::open_in_memory().unwrap();
        let repository = make(&connection);
        let error = repository.is_trusted("key-1").unwrap_err();
        let sql = error
            .downcast_ref::<PersistenceSqlError>()
            .expect("PersistenceSqlError");
        assert_eq!(sql.operation, "AuthConnectDeviceRepository.isTrusted");
        let error = repository
            .remove_all_except(None)
            .unwrap_err()
            .downcast_ref::<PersistenceSqlError>()
            .expect("PersistenceSqlError")
            .operation
            .clone();
        assert_eq!(error, "AuthConnectDeviceRepository.removeAllExcept");
    }
}
