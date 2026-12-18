#![allow(dead_code)]

//! Port of `apps/server/src/persistence/OrchestrationCommandReceipts.ts`.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationCommandReceipt {
    pub command_id: String,
    pub aggregate_kind: String,
    pub aggregate_id: String,
    pub command_type: String,
    pub accepted_at: String,
    pub result_sequence: i64,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetByCommandIdInput {
    pub command_id: String,
}

/// `OrchestrationCommandReceiptRepositoryError` (`PersistenceSqlError | PersistenceDecodeError`).
#[derive(Debug, Clone, PartialEq)]
pub struct OrchestrationCommandReceiptRepositoryError {
    pub tag: String,
    pub operation: String,
    pub detail: Option<String>,
    pub issue: Option<String>,
    pub cause: Option<Value>,
}

impl OrchestrationCommandReceiptRepositoryError {
    pub fn message(&self) -> String {
        if self.tag == "PersistenceSqlError" {
            match &self.detail {
                None => format!("SQL error in {}", self.operation),
                Some(detail) => format!("SQL error in {}: {}", self.operation, detail),
            }
        } else {
            format!(
                "Decode error in {}: {}",
                self.operation,
                self.issue.clone().unwrap_or_default()
            )
        }
    }
}

impl std::fmt::Display for OrchestrationCommandReceiptRepositoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for OrchestrationCommandReceiptRepositoryError {}

fn sql_error(operation: &str, cause: impl ToString) -> OrchestrationCommandReceiptRepositoryError {
    OrchestrationCommandReceiptRepositoryError {
        tag: "PersistenceSqlError".to_owned(),
        operation: operation.to_owned(),
        detail: None,
        issue: None,
        cause: Some(Value::String(cause.to_string())),
    }
}

// `makeOrchestrationCommandReceiptRepository`: the Effect `SqlClient` service is the connection.
pub struct OrchestrationCommandReceiptRepository<'a> {
    connection: &'a Connection,
}

#[allow(clippy::result_large_err)]
impl<'a> OrchestrationCommandReceiptRepository<'a> {
    pub fn new(connection: &'a Connection) -> Self {
        Self { connection }
    }

    fn upsert_inner(&self, receipt: &OrchestrationCommandReceipt) -> rusqlite::Result<()> {
        self.connection.execute(
            r#"
            INSERT INTO orchestration_command_receipts (
              command_id,
              aggregate_kind,
              aggregate_id,
              command_type,
              accepted_at,
              result_sequence,
              status,
              error
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT (command_id)
            DO UPDATE SET
              aggregate_kind = excluded.aggregate_kind,
              aggregate_id = excluded.aggregate_id,
              command_type = excluded.command_type,
              accepted_at = excluded.accepted_at,
              result_sequence = excluded.result_sequence,
              status = excluded.status,
              error = excluded.error
            "#,
            params![
                receipt.command_id,
                receipt.aggregate_kind,
                receipt.aggregate_id,
                receipt.command_type,
                receipt.accepted_at,
                receipt.result_sequence,
                receipt.status,
                receipt.error,
            ],
        )?;
        Ok(())
    }

    pub fn upsert(
        &self,
        receipt: &OrchestrationCommandReceipt,
    ) -> Result<(), OrchestrationCommandReceiptRepositoryError> {
        self.upsert_inner(receipt)
            .map_err(|error| sql_error("OrchestrationCommandReceiptRepository.upsert:query", error))
    }

    pub fn insert_if_absent(
        &self,
        receipt: &OrchestrationCommandReceipt,
    ) -> Result<bool, OrchestrationCommandReceiptRepositoryError> {
        let inserted = self
            .connection
            .query_row(
                r#"
                INSERT INTO orchestration_command_receipts (
                  command_id,
                  aggregate_kind,
                  aggregate_id,
                  command_type,
                  accepted_at,
                  result_sequence,
                  status,
                  error
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                ON CONFLICT(command_id) DO NOTHING
                RETURNING command_id
                "#,
                params![
                    receipt.command_id,
                    receipt.aggregate_kind,
                    receipt.aggregate_id,
                    receipt.command_type,
                    receipt.accepted_at,
                    receipt.result_sequence,
                    receipt.status,
                    receipt.error,
                ],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|error| {
                sql_error(
                    "OrchestrationCommandReceiptRepository.insertIfAbsent:query",
                    error,
                )
            })?;
        Ok(inserted.is_some())
    }

    pub fn get_by_command_id(
        &self,
        input: &GetByCommandIdInput,
    ) -> Result<Option<OrchestrationCommandReceipt>, OrchestrationCommandReceiptRepositoryError>
    {
        self.connection
            .query_row(
                r#"
                SELECT
                  command_id AS "commandId",
                  aggregate_kind AS "aggregateKind",
                  aggregate_id AS "aggregateId",
                  command_type AS "commandType",
                  accepted_at AS "acceptedAt",
                  result_sequence AS "resultSequence",
                  status,
                  error
                FROM orchestration_command_receipts
                WHERE command_id = ?1
                "#,
                params![input.command_id],
                |row| {
                    Ok(OrchestrationCommandReceipt {
                        command_id: row.get(0)?,
                        aggregate_kind: row.get(1)?,
                        aggregate_id: row.get(2)?,
                        command_type: row.get(3)?,
                        accepted_at: row.get(4)?,
                        result_sequence: row.get(5)?,
                        status: row.get(6)?,
                        error: row.get(7)?,
                    })
                },
            )
            .optional()
            .map_err(|error| {
                sql_error(
                    "OrchestrationCommandReceiptRepository.getByCommandId:query",
                    error,
                )
            })
    }
}

pub fn make_orchestration_command_receipt_repository(
    connection: &Connection,
) -> OrchestrationCommandReceiptRepository<'_> {
    OrchestrationCommandReceiptRepository::new(connection)
}

/// The `layer` value for a given connection.
pub fn layer(connection: &Connection) -> OrchestrationCommandReceiptRepository<'_> {
    make_orchestration_command_receipt_repository(connection)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                r#"
                CREATE TABLE orchestration_command_receipts (
                  command_id TEXT PRIMARY KEY,
                  aggregate_kind TEXT NOT NULL,
                  aggregate_id TEXT NOT NULL,
                  command_type TEXT NOT NULL,
                  accepted_at TEXT NOT NULL,
                  result_sequence INTEGER NOT NULL,
                  status TEXT NOT NULL,
                  error TEXT
                );
                "#,
            )
            .unwrap();
        connection
    }

    fn receipt() -> OrchestrationCommandReceipt {
        OrchestrationCommandReceipt {
            command_id: "command:1".to_owned(),
            aggregate_kind: "project".to_owned(),
            aggregate_id: "project:1".to_owned(),
            command_type: "project.create".to_owned(),
            accepted_at: "2026-01-01T00:00:00.000Z".to_owned(),
            result_sequence: 1,
            status: "accepted".to_owned(),
            error: None,
        }
    }

    #[test]
    fn upserts_and_reads_a_receipt() {
        let connection = fixture();
        let repository = layer(&connection);
        repository.upsert(&receipt()).unwrap();
        assert_eq!(
            repository
                .get_by_command_id(&GetByCommandIdInput {
                    command_id: "command:1".to_owned(),
                })
                .unwrap(),
            Some(receipt())
        );
    }

    #[test]
    fn inserts_only_when_absent_and_reports_whether_the_row_was_inserted() {
        let connection = fixture();
        let repository = make_orchestration_command_receipt_repository(&connection);
        assert!(repository.insert_if_absent(&receipt()).unwrap());
        let mut changed = receipt();
        changed.status = "rejected".to_owned();
        changed.error = Some("already planned".to_owned());
        assert!(!repository.insert_if_absent(&changed).unwrap());
        assert_eq!(
            repository
                .get_by_command_id(&GetByCommandIdInput {
                    command_id: "command:1".to_owned(),
                })
                .unwrap(),
            Some(receipt())
        );
    }

    #[test]
    fn upsert_replaces_the_existing_receipt_and_returns_none_when_missing() {
        let connection = fixture();
        let repository = layer(&connection);
        assert_eq!(
            repository
                .get_by_command_id(&GetByCommandIdInput {
                    command_id: "command:1".to_owned(),
                })
                .unwrap(),
            None
        );
        repository.upsert(&receipt()).unwrap();
        let mut replacement = receipt();
        replacement.result_sequence = 7;
        replacement.status = "rejected".to_owned();
        replacement.error = Some("rejected".to_owned());
        repository.upsert(&replacement).unwrap();
        assert_eq!(
            repository
                .get_by_command_id(&GetByCommandIdInput {
                    command_id: "command:1".to_owned(),
                })
                .unwrap(),
            Some(replacement)
        );
    }

    #[test]
    fn reports_sql_errors_with_the_operation_name() {
        let connection = Connection::open_in_memory().unwrap();
        let repository = layer(&connection);
        let error = repository.upsert(&receipt()).unwrap_err();
        assert_eq!(error.tag, "PersistenceSqlError");
        assert_eq!(
            error.operation,
            "OrchestrationCommandReceiptRepository.upsert:query"
        );
        assert_eq!(
            error.message(),
            "SQL error in OrchestrationCommandReceiptRepository.upsert:query"
        );
    }
}
