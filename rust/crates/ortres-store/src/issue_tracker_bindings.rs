#![allow(dead_code)]

//! Port of `apps/server/src/persistence/IssueTrackerBindings.ts`.

use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};

use crate::errors::{
    IssueTrackerBindingsRepositoryError, PersistenceDecodeError, PersistenceSqlError,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingRow {
    pub project_id: String,
    pub tracker: String,
    pub account_id: Option<String>,
    pub scope: String,
    pub additional_scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRow {
    pub tracker: String,
    pub account_id: String,
}

pub struct IssueTrackerBindingsRepository<'a> {
    connection: &'a Connection,
}

fn sql_error(operation: &str, cause: impl ToString) -> IssueTrackerBindingsRepositoryError {
    Box::new(PersistenceSqlError {
        operation: operation.to_owned(),
        detail: None,
        correlation: None,
        cause: Some(Value::String(cause.to_string())),
    })
}

fn decode_error(operation: &str, issue: &str) -> IssueTrackerBindingsRepositoryError {
    Box::new(PersistenceDecodeError {
        operation: operation.to_owned(),
        issue: issue.to_owned(),
        correlation: None,
        cause: None,
    })
}

/// `toSqlOrDecodeError`: decode failures map to the decode error, everything else to SQL.
fn to_sql_or_decode_error(
    sql_operation: &str,
    decode_operation: &str,
    schema_error: bool,
    cause: impl ToString,
) -> IssueTrackerBindingsRepositoryError {
    if schema_error {
        decode_error(decode_operation, "SchemaError")
    } else {
        sql_error(sql_operation, cause)
    }
}

/// `encodeAdditionalScopes`: the column stores the JSON array of scope strings.
pub fn encode_additional_scopes(
    value: &Value,
) -> Result<String, IssueTrackerBindingsRepositoryError> {
    let Some(items) = value.as_array() else {
        return Err(to_sql_or_decode_error(
            "IssueTrackerBindingsRepository.encodeAdditionalScopes",
            "IssueTrackerBinding",
            true,
            "additionalScopes must be an array of strings",
        ));
    };
    if !items.iter().all(Value::is_string) {
        return Err(to_sql_or_decode_error(
            "IssueTrackerBindingsRepository.encodeAdditionalScopes",
            "IssueTrackerBinding",
            true,
            "additionalScopes must be an array of strings",
        ));
    }
    serde_json::to_string(items).map_err(|error| {
        to_sql_or_decode_error(
            "IssueTrackerBindingsRepository.encodeAdditionalScopes",
            "IssueTrackerBinding",
            false,
            error,
        )
    })
}

fn parse_additional_scopes(raw: &str) -> Option<Vec<String>> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let items = parsed.as_array()?;
    let mut scopes = Vec::with_capacity(items.len());
    for item in items {
        scopes.push(item.as_str()?.to_owned());
    }
    Some(scopes)
}

fn binding_to_json(row: &BindingRow) -> Value {
    let mut binding = Map::new();
    binding.insert("tracker".to_owned(), Value::String(row.tracker.clone()));
    binding.insert("scope".to_owned(), Value::String(row.scope.clone()));
    if let Some(account_id) = &row.account_id {
        binding.insert("accountId".to_owned(), Value::String(account_id.clone()));
    }
    if !row.additional_scopes.is_empty() {
        binding.insert(
            "additionalScopes".to_owned(),
            Value::Array(
                row.additional_scopes
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
    Value::Object(binding)
}

impl<'a> IssueTrackerBindingsRepository<'a> {
    pub fn new(connection: &'a Connection) -> Self {
        Self { connection }
    }

    fn select_bindings(
        &self,
        project_id: Option<&str>,
    ) -> Result<Vec<BindingRow>, IssueTrackerBindingsRepositoryError> {
        let sql = r#"
            SELECT project_id AS "projectId", tracker AS "tracker", account_id AS "accountId",
              scope AS "scope", additional_scopes AS "additionalScopes"
            FROM issue_tracker_bindings
        "#;
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<(BindingRow, String)> {
            let additional_scopes: String = row.get(4)?;
            Ok((
                BindingRow {
                    project_id: row.get(0)?,
                    tracker: row.get(1)?,
                    account_id: row.get(2)?,
                    scope: row.get(3)?,
                    additional_scopes: Vec::new(),
                },
                additional_scopes,
            ))
        };
        let mut rows: Vec<(BindingRow, String)> = Vec::new();
        match project_id {
            None => {
                let mut statement = self.connection.prepare(sql).map_err(|error| {
                    to_sql_or_decode_error(
                        "listIssueTrackerBindings",
                        "IssueTrackerBinding",
                        false,
                        error,
                    )
                })?;
                let mapped = statement.query_map([], map_row).map_err(|error| {
                    to_sql_or_decode_error(
                        "listIssueTrackerBindings",
                        "IssueTrackerBinding",
                        false,
                        error,
                    )
                })?;
                for row in mapped {
                    rows.push(row.map_err(|error| {
                        to_sql_or_decode_error(
                            "listIssueTrackerBindings",
                            "IssueTrackerBinding",
                            false,
                            error,
                        )
                    })?);
                }
            }
            Some(project_id) => {
                let query = format!("{sql} WHERE project_id = ?1");
                let mut statement = self.connection.prepare(&query).map_err(|error| {
                    to_sql_or_decode_error(
                        "listIssueTrackerBindings",
                        "IssueTrackerBinding",
                        false,
                        error,
                    )
                })?;
                let mapped =
                    statement
                        .query_map(params![project_id], map_row)
                        .map_err(|error| {
                            to_sql_or_decode_error(
                                "listIssueTrackerBindings",
                                "IssueTrackerBinding",
                                false,
                                error,
                            )
                        })?;
                for row in mapped {
                    rows.push(row.map_err(|error| {
                        to_sql_or_decode_error(
                            "listIssueTrackerBindings",
                            "IssueTrackerBinding",
                            false,
                            error,
                        )
                    })?);
                }
            }
        }
        let mut bindings = Vec::with_capacity(rows.len());
        for (mut binding, raw_scopes) in rows {
            binding.additional_scopes = parse_additional_scopes(&raw_scopes).ok_or_else(|| {
                to_sql_or_decode_error(
                    "listIssueTrackerBindings",
                    "IssueTrackerBinding",
                    true,
                    "bad additionalScopes",
                )
            })?;
            bindings.push(binding);
        }
        Ok(bindings)
    }

    pub fn list(
        &self,
        project_id: Option<&str>,
    ) -> Result<Vec<(String, Value)>, IssueTrackerBindingsRepositoryError> {
        let rows = self.select_bindings(project_id)?;
        Ok(rows
            .iter()
            .map(|row| (row.project_id.clone(), binding_to_json(row)))
            .collect())
    }

    pub fn set(
        &self,
        project_id: &str,
        binding: Option<&Value>,
        updated_at: &str,
    ) -> Result<(), IssueTrackerBindingsRepositoryError> {
        let Some(binding) = binding.filter(|value| !value.is_null()) else {
            self.connection
                .execute(
                    "DELETE FROM issue_tracker_bindings WHERE project_id = ?1",
                    params![project_id],
                )
                .map_err(|error| {
                    to_sql_or_decode_error(
                        "setIssueTrackerBinding",
                        "IssueTrackerBinding",
                        false,
                        error,
                    )
                })?;
            return Ok(());
        };
        let object = binding.as_object().ok_or_else(|| {
            to_sql_or_decode_error(
                "setIssueTrackerBinding",
                "IssueTrackerBinding",
                true,
                "binding must be an object",
            )
        })?;
        let tracker = object
            .get("tracker")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                to_sql_or_decode_error(
                    "setIssueTrackerBinding",
                    "IssueTrackerBinding",
                    true,
                    "binding.tracker must be a string",
                )
            })?;
        let scope = object.get("scope").and_then(Value::as_str).ok_or_else(|| {
            to_sql_or_decode_error(
                "setIssueTrackerBinding",
                "IssueTrackerBinding",
                true,
                "binding.scope must be a string",
            )
        })?;
        let account_id = match object.get("accountId") {
            None | Some(Value::Null) => None,
            Some(Value::String(account_id)) => Some(account_id.clone()),
            Some(_) => {
                return Err(to_sql_or_decode_error(
                    "setIssueTrackerBinding",
                    "IssueTrackerBinding",
                    true,
                    "binding.accountId must be a string",
                ));
            }
        };
        let additional_scopes =
            encode_additional_scopes(object.get("additionalScopes").unwrap_or(&json!([])))?;
        self.connection
            .execute(
                r#"
                INSERT INTO issue_tracker_bindings (project_id, tracker, account_id, scope, additional_scopes, updated_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                ON CONFLICT (project_id)
                DO UPDATE SET tracker = excluded.tracker, account_id = excluded.account_id,
                  scope = excluded.scope, additional_scopes = excluded.additional_scopes,
                  updated_at = excluded.updated_at
                "#,
                params![project_id, tracker, account_id, scope, additional_scopes, updated_at],
            )
            .map_err(|error| {
                to_sql_or_decode_error("setIssueTrackerBinding", "IssueTrackerBinding", false, error)
            })?;
        Ok(())
    }

    pub fn remove_account(
        &mut self,
        tracker: &str,
        account_id: Option<&str>,
    ) -> Result<(), IssueTrackerBindingsRepositoryError> {
        let transaction = self.connection.unchecked_transaction().map_err(|error| {
            to_sql_or_decode_error(
                "removeIssueTrackerAccount",
                "IssueTrackerAccount",
                false,
                error,
            )
        })?;
        match account_id {
            None => {
                transaction
                    .execute(
                        "DELETE FROM issue_tracker_bindings WHERE tracker = ?1 AND account_id IS NULL",
                        params![tracker],
                    )
                    .map_err(|error| sql_error("removeIssueTrackerAccount", error))?;
            }
            Some(account_id) => {
                transaction
                    .execute(
                        "DELETE FROM issue_tracker_bindings WHERE tracker = ?1 AND account_id = ?2",
                        params![tracker, account_id],
                    )
                    .map_err(|error| sql_error("removeIssueTrackerAccount", error))?;
                transaction
                    .execute(
                        "DELETE FROM issue_tracker_accounts WHERE tracker = ?1 AND account_id = ?2",
                        params![tracker, account_id],
                    )
                    .map_err(|error| sql_error("removeIssueTrackerAccount", error))?;
            }
        }
        transaction
            .commit()
            .map_err(|error| sql_error("removeIssueTrackerAccount", error))
    }

    pub fn list_accounts(&self) -> Result<Vec<AccountRow>, IssueTrackerBindingsRepositoryError> {
        let mut statement = self
            .connection
            .prepare(
                r#"
                SELECT tracker AS "tracker", account_id AS "accountId"
                FROM issue_tracker_accounts
                ORDER BY created_at, account_id
                "#,
            )
            .map_err(|error| {
                to_sql_or_decode_error(
                    "listIssueTrackerAccounts",
                    "IssueTrackerAccount",
                    false,
                    error,
                )
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok(AccountRow {
                    tracker: row.get(0)?,
                    account_id: row.get(1)?,
                })
            })
            .map_err(|error| {
                to_sql_or_decode_error(
                    "listIssueTrackerAccounts",
                    "IssueTrackerAccount",
                    false,
                    error,
                )
            })?;
        let mut accounts = Vec::new();
        for row in rows {
            accounts.push(row.map_err(|error| {
                to_sql_or_decode_error(
                    "listIssueTrackerAccounts",
                    "IssueTrackerAccount",
                    false,
                    error,
                )
            })?);
        }
        Ok(accounts)
    }

    pub fn add_account(
        &self,
        tracker: &str,
        account_id: &str,
        created_at: &str,
    ) -> Result<(), IssueTrackerBindingsRepositoryError> {
        self.connection
            .execute(
                r#"
                INSERT INTO issue_tracker_accounts (tracker, account_id, created_at)
                VALUES (?1, ?2, ?3)
                "#,
                params![tracker, account_id, created_at],
            )
            .map_err(|error| sql_error("addIssueTrackerAccount", error))?;
        Ok(())
    }
}

pub fn make(connection: &Connection) -> IssueTrackerBindingsRepository<'_> {
    IssueTrackerBindingsRepository::new(connection)
}

/// The `layer` value for a given connection.
pub fn layer(connection: &Connection) -> IssueTrackerBindingsRepository<'_> {
    make(connection)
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
                CREATE TABLE issue_tracker_bindings (
                  project_id TEXT PRIMARY KEY,
                  tracker TEXT NOT NULL,
                  account_id TEXT,
                  scope TEXT NOT NULL,
                  additional_scopes TEXT NOT NULL,
                  updated_at TEXT NOT NULL
                );
                CREATE TABLE issue_tracker_accounts (
                  tracker TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  created_at TEXT NOT NULL,
                  PRIMARY KEY (tracker, account_id)
                );
                "#,
            )
            .unwrap();
        connection
    }

    fn binding(tracker: &str, scope: &str) -> Value {
        json!({"tracker": tracker, "scope": scope})
    }

    #[test]
    fn sets_lists_and_unbinds_project_bindings() {
        let connection = fixture();
        let repository = layer(&connection);
        repository
            .set("p1", Some(&binding("jira", "TEAM")), "t0")
            .unwrap();
        repository
            .set(
                "p2",
                Some(&json!({"tracker": "linear", "accountId": "acct-1", "scope": "ENG", "additionalScopes": ["OPS", "QA"]})),
                "t1",
            )
            .unwrap();
        assert_eq!(
            repository.list(None).unwrap(),
            vec![
                ("p1".to_owned(), json!({"tracker": "jira", "scope": "TEAM"})),
                (
                    "p2".to_owned(),
                    json!({"tracker": "linear", "scope": "ENG", "accountId": "acct-1", "additionalScopes": ["OPS", "QA"]})
                ),
            ]
        );
        assert_eq!(
            repository.list(Some("p2")).unwrap(),
            vec![(
                "p2".to_owned(),
                json!({"tracker": "linear", "scope": "ENG", "accountId": "acct-1", "additionalScopes": ["OPS", "QA"]})
            )]
        );
        repository
            .set(
                "p1",
                Some(&json!({"tracker": "jira", "scope": "NEW"})),
                "t2",
            )
            .unwrap();
        assert_eq!(repository.list(Some("p1")).unwrap()[0].1["scope"], "NEW");
        repository.set("p1", None, "t3").unwrap();
        assert_eq!(repository.list(Some("p1")).unwrap(), Vec::new());
        assert_eq!(repository.list(None).unwrap().len(), 1);
    }

    #[test]
    fn adds_lists_and_removes_accounts_and_their_bindings() {
        let mut connection = fixture();
        let repository = make(&connection);
        repository.add_account("linear", "acct-2", "t2").unwrap();
        repository.add_account("linear", "acct-1", "t1").unwrap();
        repository.add_account("jira", "acct-9", "t0").unwrap();
        repository
            .set("p1", Some(&binding("linear", "S1")), "t0")
            .unwrap();
        repository
            .set(
                "p2",
                Some(&json!({"tracker": "linear", "accountId": "acct-1", "scope": "S2"})),
                "t1",
            )
            .unwrap();
        assert_eq!(
            repository.list_accounts().unwrap(),
            vec![
                AccountRow {
                    tracker: "jira".to_owned(),
                    account_id: "acct-9".to_owned()
                },
                AccountRow {
                    tracker: "linear".to_owned(),
                    account_id: "acct-1".to_owned()
                },
                AccountRow {
                    tracker: "linear".to_owned(),
                    account_id: "acct-2".to_owned()
                },
            ]
        );
        let mut repository = make(&connection);
        repository.remove_account("linear", Some("acct-1")).unwrap();
        assert_eq!(
            repository.list(None).unwrap(),
            vec![("p1".to_owned(), json!({"tracker": "linear", "scope": "S1"}))]
        );
        assert_eq!(
            repository.list_accounts().unwrap(),
            vec![
                AccountRow {
                    tracker: "jira".to_owned(),
                    account_id: "acct-9".to_owned()
                },
                AccountRow {
                    tracker: "linear".to_owned(),
                    account_id: "acct-2".to_owned()
                },
            ]
        );
        // A null account unbinds first-account bindings without touching the accounts table.
        let mut repository = layer(&connection);
        repository.remove_account("linear", None).unwrap();
        assert_eq!(repository.list(None).unwrap(), Vec::new());
        assert_eq!(repository.list_accounts().unwrap().len(), 2);
        let _ = &mut connection;
    }

    #[test]
    fn rejects_invalid_bindings_and_scopes_with_decode_errors() {
        let connection = fixture();
        let repository = layer(&connection);
        let error = repository
            .set(
                "p1",
                Some(&json!({"tracker": "linear", "scope": "S", "additionalScopes": "nope"})),
                "t",
            )
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Decode error in IssueTrackerBinding: SchemaError"
        );
        let error = repository.set("p1", Some(&json!("bad")), "t").unwrap_err();
        assert_eq!(
            error.to_string(),
            "Decode error in IssueTrackerBinding: SchemaError"
        );
        assert_eq!(
            encode_additional_scopes(&json!(["A", "B"])).unwrap(),
            r#"["A","B"]"#
        );
        assert_eq!(encode_additional_scopes(&json!([])).unwrap(), "[]");
        assert!(encode_additional_scopes(&json!([1])).is_err());
    }

    #[test]
    fn reports_sql_errors_with_the_operation_names() {
        let connection = Connection::open_in_memory().unwrap();
        let repository = layer(&connection);
        let error = repository.list(None).unwrap_err();
        assert_eq!(error.to_string(), "SQL error in listIssueTrackerBindings");
        let error = repository.add_account("linear", "a", "t").unwrap_err();
        assert_eq!(error.to_string(), "SQL error in addIssueTrackerAccount");
        let error = repository
            .set("p1", Some(&binding("linear", "S")), "t")
            .unwrap_err();
        assert_eq!(error.to_string(), "SQL error in setIssueTrackerBinding");
        let error = repository.list_accounts().unwrap_err();
        assert_eq!(error.to_string(), "SQL error in listIssueTrackerAccounts");
    }
}
