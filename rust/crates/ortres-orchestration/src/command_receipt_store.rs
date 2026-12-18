#![allow(dead_code)]

//! `apps/server/src/orchestration-v2/CommandReceiptStore.ts`: V2 command receipts in front of the
//! `OrchestrationCommandReceipts` repository, with thread and project receipt shapes.

use std::fmt;

use ortres_store::orchestration_command_receipts::{
    GetByCommandIdInput, OrchestrationCommandReceipt, OrchestrationCommandReceiptRepository,
    OrchestrationCommandReceiptRepositoryError, make_orchestration_command_receipt_repository,
};
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

#[derive(Debug, Clone, PartialEq)]
pub struct CommandReceiptStoreWriteError {
    pub command_id: String,
    pub cause: Option<Value>,
}

impl CommandReceiptStoreWriteError {
    pub fn message(&self) -> String {
        format!(
            "Failed to write orchestration V2 command receipt {}.",
            self.command_id
        )
    }
}

impl fmt::Display for CommandReceiptStoreWriteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for CommandReceiptStoreWriteError {}

#[derive(Debug, Clone, PartialEq)]
pub struct CommandReceiptStoreReadError {
    pub command_id: String,
    pub cause: Option<Value>,
}

impl CommandReceiptStoreReadError {
    pub fn message(&self) -> String {
        format!(
            "Failed to read orchestration V2 command receipt {}.",
            self.command_id
        )
    }
}

impl fmt::Display for CommandReceiptStoreReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for CommandReceiptStoreReadError {}

/// `CommandReceiptStoreV2Error = CommandReceiptStoreWriteError | CommandReceiptStoreReadError`.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandReceiptStoreV2Error {
    Write(CommandReceiptStoreWriteError),
    Read(CommandReceiptStoreReadError),
}

impl fmt::Display for CommandReceiptStoreV2Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Write(error) => error.fmt(formatter),
            Self::Read(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for CommandReceiptStoreV2Error {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandReceiptV2Status {
    Accepted,
    Rejected,
}

impl CommandReceiptV2Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "accepted" => Some(Self::Accepted),
            "rejected" => Some(Self::Rejected),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandReceiptV2 {
    pub command_id: String,
    pub thread_id: String,
    pub command_type: String,
    pub accepted_at: String,
    pub result_sequence: i64,
    pub status: CommandReceiptV2Status,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCommandReceiptV2 {
    pub command_id: String,
    pub project_id: String,
    pub command_type: String,
    pub accepted_at: String,
    pub result_sequence: i64,
    pub status: CommandReceiptV2Status,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnyCommandReceiptV2 {
    Thread(CommandReceiptV2),
    Project(ProjectCommandReceiptV2),
}

impl AnyCommandReceiptV2 {
    fn command_id(&self) -> &str {
        match self {
            Self::Thread(receipt) => &receipt.command_id,
            Self::Project(receipt) => &receipt.command_id,
        }
    }
}

pub trait CommandReceiptStoreV2Shape {
    fn insert_if_absent(
        &self,
        receipt: &AnyCommandReceiptV2,
    ) -> Result<bool, CommandReceiptStoreV2Error>;

    fn upsert(&self, receipt: &AnyCommandReceiptV2) -> Result<(), CommandReceiptStoreV2Error>;

    /// None for project command ids.
    fn get_by_command_id(
        &self,
        command_id: &str,
    ) -> Result<Option<CommandReceiptV2>, CommandReceiptStoreV2Error>;

    /// None for thread command ids.
    fn get_project_by_command_id(
        &self,
        command_id: &str,
    ) -> Result<Option<ProjectCommandReceiptV2>, CommandReceiptStoreV2Error>;
}

pub struct CommandReceiptStoreV2<'a> {
    receipts: OrchestrationCommandReceiptRepository<'a>,
}

fn is_iso_datetime(text: &str) -> bool {
    OffsetDateTime::parse(text, &Rfc3339).is_ok()
}

/// `decodeReceipt`: the repository row as a thread command receipt, or `None` when the wire
/// fields do not decode.
fn decode_receipt(receipt: &OrchestrationCommandReceipt) -> Option<CommandReceiptV2> {
    let status = CommandReceiptV2Status::parse(&receipt.status)?;
    if receipt.result_sequence < 0 || !is_iso_datetime(&receipt.accepted_at) {
        return None;
    }
    Some(CommandReceiptV2 {
        command_id: receipt.command_id.clone(),
        thread_id: receipt.aggregate_id.clone(),
        command_type: receipt.command_type.clone(),
        accepted_at: receipt.accepted_at.clone(),
        result_sequence: receipt.result_sequence,
        status,
        error: receipt.error.clone(),
    })
}

/// `decodeProjectReceipt`: the repository row as a project command receipt.
fn decode_project_receipt(
    receipt: &OrchestrationCommandReceipt,
) -> Option<ProjectCommandReceiptV2> {
    let status = CommandReceiptV2Status::parse(&receipt.status)?;
    if receipt.result_sequence < 0 || !is_iso_datetime(&receipt.accepted_at) {
        return None;
    }
    Some(ProjectCommandReceiptV2 {
        command_id: receipt.command_id.clone(),
        project_id: receipt.aggregate_id.clone(),
        command_type: receipt.command_type.clone(),
        accepted_at: receipt.accepted_at.clone(),
        result_sequence: receipt.result_sequence,
        status,
        error: receipt.error.clone(),
    })
}

fn from_application_receipt(receipt: &OrchestrationCommandReceipt) -> Option<CommandReceiptV2> {
    decode_receipt(receipt)
}

fn to_application_receipt(receipt: &AnyCommandReceiptV2) -> OrchestrationCommandReceipt {
    match receipt {
        AnyCommandReceiptV2::Thread(receipt) => OrchestrationCommandReceipt {
            command_id: receipt.command_id.clone(),
            aggregate_kind: "thread".to_owned(),
            aggregate_id: receipt.thread_id.clone(),
            command_type: receipt.command_type.clone(),
            accepted_at: receipt.accepted_at.clone(),
            result_sequence: receipt.result_sequence,
            status: receipt.status.as_str().to_owned(),
            error: receipt.error.clone(),
        },
        AnyCommandReceiptV2::Project(receipt) => OrchestrationCommandReceipt {
            command_id: receipt.command_id.clone(),
            aggregate_kind: "project".to_owned(),
            aggregate_id: receipt.project_id.clone(),
            command_type: receipt.command_type.clone(),
            accepted_at: receipt.accepted_at.clone(),
            result_sequence: receipt.result_sequence,
            status: receipt.status.as_str().to_owned(),
            error: receipt.error.clone(),
        },
    }
}

fn write_error(
    command_id: &str,
    cause: Option<&OrchestrationCommandReceiptRepositoryError>,
) -> CommandReceiptStoreV2Error {
    CommandReceiptStoreV2Error::Write(CommandReceiptStoreWriteError {
        command_id: command_id.to_owned(),
        cause: cause.map(|error| Value::String(error.message())),
    })
}

fn read_error(
    command_id: &str,
    cause: Option<&OrchestrationCommandReceiptRepositoryError>,
) -> CommandReceiptStoreV2Error {
    CommandReceiptStoreV2Error::Read(CommandReceiptStoreReadError {
        command_id: command_id.to_owned(),
        cause: cause.map(|error| Value::String(error.message())),
    })
}

fn layer_base(receipts: OrchestrationCommandReceiptRepository<'_>) -> CommandReceiptStoreV2<'_> {
    CommandReceiptStoreV2 { receipts }
}

/// The receipt store backed by the provided application receipt repository.
pub fn layer_from_application_receipts(
    receipts: OrchestrationCommandReceiptRepository<'_>,
) -> CommandReceiptStoreV2<'_> {
    layer_base(receipts)
}

/// The receipt store backed by the orchestration command receipts table on `connection`.
pub fn layer(connection: &rusqlite::Connection) -> CommandReceiptStoreV2<'_> {
    layer_base(make_orchestration_command_receipt_repository(connection))
}

impl CommandReceiptStoreV2Shape for CommandReceiptStoreV2<'_> {
    fn insert_if_absent(
        &self,
        receipt: &AnyCommandReceiptV2,
    ) -> Result<bool, CommandReceiptStoreV2Error> {
        let command_id = receipt.command_id();
        self.receipts
            .insert_if_absent(&to_application_receipt(receipt))
            .map_err(|error| write_error(command_id, Some(&error)))
    }

    fn upsert(&self, receipt: &AnyCommandReceiptV2) -> Result<(), CommandReceiptStoreV2Error> {
        let command_id = receipt.command_id();
        self.receipts
            .upsert(&to_application_receipt(receipt))
            .map_err(|error| write_error(command_id, Some(&error)))
    }

    fn get_by_command_id(
        &self,
        command_id: &str,
    ) -> Result<Option<CommandReceiptV2>, CommandReceiptStoreV2Error> {
        let receipt = self
            .receipts
            .get_by_command_id(&GetByCommandIdInput {
                command_id: command_id.to_owned(),
            })
            .map_err(|error| read_error(command_id, Some(&error)))?;
        let Some(receipt) = receipt else {
            return Ok(None);
        };
        if receipt.aggregate_kind != "thread" {
            return Ok(None);
        }
        match from_application_receipt(&receipt) {
            Some(decoded) => Ok(Some(decoded)),
            None => Err(read_error(command_id, None)),
        }
    }

    fn get_project_by_command_id(
        &self,
        command_id: &str,
    ) -> Result<Option<ProjectCommandReceiptV2>, CommandReceiptStoreV2Error> {
        let receipt = self
            .receipts
            .get_by_command_id(&GetByCommandIdInput {
                command_id: command_id.to_owned(),
            })
            .map_err(|error| read_error(command_id, Some(&error)))?;
        let Some(receipt) = receipt else {
            return Ok(None);
        };
        if receipt.aggregate_kind != "project" {
            return Ok(None);
        }
        match decode_project_receipt(&receipt) {
            Some(decoded) => Ok(Some(decoded)),
            None => Err(read_error(command_id, None)),
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rusqlite::Connection;

    use super::*;

    const ACCEPTED_AT: &str = "2026-01-02T03:04:05.000Z";

    const SCHEMA: &str = "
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
    ";

    fn connection() -> Result<Connection, rusqlite::Error> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(SCHEMA)?;
        Ok(connection)
    }

    fn thread_receipt(command_id: &str, status: CommandReceiptV2Status) -> AnyCommandReceiptV2 {
        AnyCommandReceiptV2::Thread(CommandReceiptV2 {
            command_id: command_id.to_owned(),
            thread_id: "thread-1".to_owned(),
            command_type: "thread.send".to_owned(),
            accepted_at: ACCEPTED_AT.to_owned(),
            result_sequence: 4,
            status,
            error: Some("rejected because old".to_owned()),
        })
    }

    fn project_receipt(command_id: &str) -> AnyCommandReceiptV2 {
        AnyCommandReceiptV2::Project(ProjectCommandReceiptV2 {
            command_id: command_id.to_owned(),
            project_id: "project-1".to_owned(),
            command_type: "project.create".to_owned(),
            accepted_at: ACCEPTED_AT.to_owned(),
            result_sequence: 9,
            status: CommandReceiptV2Status::Accepted,
            error: None,
        })
    }

    #[test]
    fn inserts_a_thread_receipt_once_and_reads_it_back() -> Result<(), Box<dyn std::error::Error>> {
        let connection = connection()?;
        let store = layer(&connection);
        let receipt = thread_receipt("command-1", CommandReceiptV2Status::Accepted);
        assert_eq!(store.insert_if_absent(&receipt)?, true);
        assert_eq!(store.insert_if_absent(&receipt)?, false);
        assert_eq!(
            store.get_by_command_id("command-1")?,
            Some(CommandReceiptV2 {
                command_id: "command-1".to_owned(),
                thread_id: "thread-1".to_owned(),
                command_type: "thread.send".to_owned(),
                accepted_at: ACCEPTED_AT.to_owned(),
                result_sequence: 4,
                status: CommandReceiptV2Status::Accepted,
                error: Some("rejected because old".to_owned()),
            })
        );
        assert_eq!(store.get_project_by_command_id("command-1")?, None);
        Ok(())
    }

    #[test]
    fn upserts_replaces_and_keeps_project_and_thread_receipts_apart()
    -> Result<(), Box<dyn std::error::Error>> {
        let connection = connection()?;
        let store = layer(&connection);
        store.upsert(&thread_receipt(
            "command-1",
            CommandReceiptV2Status::Accepted,
        ))?;
        store.upsert(&thread_receipt(
            "command-1",
            CommandReceiptV2Status::Rejected,
        ))?;
        let thread = store.get_by_command_id("command-1")?;
        assert_eq!(
            thread.map(|receipt| receipt.status),
            Some(CommandReceiptV2Status::Rejected)
        );

        store.upsert(&project_receipt("project-command"))?;
        assert_eq!(
            store.get_project_by_command_id("project-command")?,
            Some(ProjectCommandReceiptV2 {
                command_id: "project-command".to_owned(),
                project_id: "project-1".to_owned(),
                command_type: "project.create".to_owned(),
                accepted_at: ACCEPTED_AT.to_owned(),
                result_sequence: 9,
                status: CommandReceiptV2Status::Accepted,
                error: None,
            })
        );
        assert_eq!(store.get_by_command_id("project-command")?, None);
        assert_eq!(store.get_project_by_command_id("command-1")?, None);
        assert_eq!(store.get_by_command_id("missing")?, None);
        Ok(())
    }

    #[test]
    fn accepts_a_repository_from_layer_from_application_receipts()
    -> Result<(), Box<dyn std::error::Error>> {
        let connection = connection()?;
        let repository = make_orchestration_command_receipt_repository(&connection);
        let store = layer_from_application_receipts(repository);
        store.upsert(&thread_receipt(
            "command-1",
            CommandReceiptV2Status::Accepted,
        ))?;
        assert_eq!(store.get_by_command_id("command-1")?.is_some(), true);
        Ok(())
    }

    #[test]
    fn maps_repository_failures_to_write_and_read_errors() -> Result<(), Box<dyn std::error::Error>>
    {
        let empty = Connection::open_in_memory()?;
        let store = layer(&empty);
        let receipt = thread_receipt("command-1", CommandReceiptV2Status::Accepted);
        assert_eq!(
            store.insert_if_absent(&receipt),
            Err(CommandReceiptStoreV2Error::Write(
                CommandReceiptStoreWriteError {
                    command_id: "command-1".to_owned(),
                    cause: Some(Value::String(
                        "SQL error in OrchestrationCommandReceiptRepository.insertIfAbsent:query"
                            .to_owned()
                    )),
                }
            ))
        );
        assert_eq!(
            store.upsert(&receipt),
            Err(CommandReceiptStoreV2Error::Write(
                CommandReceiptStoreWriteError {
                    command_id: "command-1".to_owned(),
                    cause: Some(Value::String(
                        "SQL error in OrchestrationCommandReceiptRepository.upsert:query"
                            .to_owned()
                    )),
                }
            ))
        );
        let read = store.get_by_command_id("command-1");
        assert!(read.is_err(), "missing table is a read error");
        let Err(read) = read else { return Ok(()) };
        assert_eq!(
            read.to_string(),
            "Failed to read orchestration V2 command receipt command-1."
        );
        assert!(store.get_project_by_command_id("command-1").is_err());
        let write = CommandReceiptStoreV2Error::Write(CommandReceiptStoreWriteError {
            command_id: "c".to_owned(),
            cause: None,
        });
        assert_eq!(
            write.to_string(),
            "Failed to write orchestration V2 command receipt c."
        );
        Ok(())
    }

    #[test]
    fn maps_undecodable_rows_to_read_errors() -> Result<(), Box<dyn std::error::Error>> {
        let connection = connection()?;
        let store = layer(&connection);
        connection.execute(
            "INSERT INTO orchestration_command_receipts
             (command_id, aggregate_kind, aggregate_id, command_type, accepted_at, result_sequence, status, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                "bad-status",
                "thread",
                "thread-1",
                "thread.send",
                ACCEPTED_AT,
                1,
                "maybe",
                None::<String>,
            ],
        )?;
        connection.execute(
            "INSERT INTO orchestration_command_receipts
             (command_id, aggregate_kind, aggregate_id, command_type, accepted_at, result_sequence, status, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                "bad-date",
                "project",
                "project-1",
                "project.create",
                "not a date",
                1,
                "accepted",
                None::<String>,
            ],
        )?;
        let bad_status = store.get_by_command_id("bad-status");
        assert!(bad_status.is_err(), "invalid status must fail to decode");
        let Err(bad_status) = bad_status else {
            return Ok(());
        };
        assert_eq!(
            bad_status.to_string(),
            "Failed to read orchestration V2 command receipt bad-status."
        );
        let bad_date = store.get_project_by_command_id("bad-date");
        assert!(bad_date.is_err(), "invalid date must fail to decode");
        let Err(bad_date) = bad_date else {
            return Ok(());
        };
        assert_eq!(
            bad_date.to_string(),
            "Failed to read orchestration V2 command receipt bad-date."
        );
        Ok(())
    }
}
