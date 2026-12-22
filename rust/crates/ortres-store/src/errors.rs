#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Errors.ts`: normalized persistence SQL/decode errors.

use std::fmt;

use serde_json::{Value, json};

/// `PersistenceErrorCorrelation`: one optional correlation field per union member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistenceErrorCorrelation {
    pub session_id: Option<String>,
    pub current_session_id: Option<String>,
    pub pairing_link_id: Option<String>,
    pub thread_id: Option<String>,
}

/// `summarizeSchemaIssue`: only issue tags, never rejected payloads.
pub fn summarize_schema_issue(issue: &Value) -> String {
    let tag = issue.get("_tag").and_then(Value::as_str).unwrap_or("");
    match tag {
        "Filter" | "Encoding" | "Pointer" => {
            let inner = issue
                .get("issue")
                .map(summarize_schema_issue)
                .unwrap_or_default();
            format!("{tag}({inner})")
        }
        "Composite" | "AnyOf" => {
            let inner = issue
                .get("issues")
                .and_then(Value::as_array)
                .map(|issues| {
                    issues
                        .iter()
                        .map(summarize_schema_issue)
                        .collect::<Vec<String>>()
                        .join(",")
                })
                .unwrap_or_default();
            format!("{tag}({inner})")
        }
        _ => tag.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PersistenceSqlError {
    pub operation: String,
    pub detail: Option<String>,
    pub correlation: Option<PersistenceErrorCorrelation>,
    pub cause: Option<Value>,
}

impl PersistenceSqlError {
    pub fn message(&self) -> String {
        match &self.detail {
            Some(detail) => format!("SQL error in {}: {detail}", self.operation),
            None => format!("SQL error in {}", self.operation),
        }
    }
}

impl fmt::Display for PersistenceSqlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for PersistenceSqlError {}

#[derive(Debug, Clone, PartialEq)]
pub struct PersistenceDecodeError {
    pub operation: String,
    pub issue: String,
    pub correlation: Option<PersistenceErrorCorrelation>,
    pub cause: Option<Value>,
}

impl PersistenceDecodeError {
    pub fn from_schema_error(
        operation: &str,
        cause: Value,
        correlation: Option<PersistenceErrorCorrelation>,
    ) -> Self {
        let issue = cause
            .get("issue")
            .map(summarize_schema_issue)
            .unwrap_or_default();
        Self {
            operation: operation.to_string(),
            issue,
            correlation,
            cause: Some(cause),
        }
    }

    pub fn message(&self) -> String {
        format!("Decode error in {}: {}", self.operation, self.issue)
    }
}

impl fmt::Display for PersistenceDecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for PersistenceDecodeError {}

fn sqlite_number_text(number: &serde_json::Number) -> String {
    if let Some(value) = number.as_i64() {
        return value.to_string();
    }
    if let Some(value) = number.as_u64() {
        return value.to_string();
    }
    number.to_string()
}

/// `sqliteCondition`: walks at most four wrapper layers looking for `errcode` + `errstr`.
pub fn sqlite_condition(cause: &Value) -> Option<String> {
    let mut value = cause;
    for _ in 0..4 {
        let Value::Object(object) = value else {
            break;
        };
        let errcode = match object.get("errcode") {
            Some(Value::Number(number)) => Some(sqlite_number_text(number)),
            _ => None,
        };
        let errstr = match object.get("errstr") {
            Some(Value::String(text)) => Some(text),
            _ => None,
        };
        if let (Some(errcode), Some(errstr)) = (errcode, errstr) {
            return Some(format!("SQLITE({errcode}) {errstr}"));
        }
        match object.get("cause") {
            Some(next) if next.is_object() => value = next,
            _ => break,
        }
    }
    None
}

/// `describeSqlCause`.
pub fn describe_sql_cause(cause: &Value) -> Option<String> {
    if let Some(issue) = cause.get("issue")
        && cause.get("errcode").is_none()
    {
        return Some(summarize_schema_issue(issue));
    }
    sqlite_condition(cause)
}

/// `toPersistenceSqlError(operation)(cause)`.
pub fn to_persistence_sql_error(
    operation: &str,
) -> impl Fn(Value) -> PersistenceSqlError + 'static {
    let operation = operation.to_string();
    move |cause: Value| {
        let detail = describe_sql_cause(&cause);
        PersistenceSqlError {
            operation: operation.clone(),
            detail,
            correlation: None,
            cause: Some(cause),
        }
    }
}

/// A failed statement as node:sqlite throws it.
pub fn sqlite_error_cause(error: &rusqlite::Error) -> Value {
    match error {
        rusqlite::Error::SqliteFailure(failure, message) => {
            let errcode = failure.extended_code.get();
            let errstr = rusqlite::ffi::code_to_str(errcode);
            json!({
                "message": message.as_deref().unwrap_or(errstr),
                "errcode": errcode,
                "errstr": errstr,
            })
        }
        error => json!({ "message": error.to_string() }),
    }
}

/// `toPersistenceDecodeError(operation)(cause)`.
pub fn to_persistence_decode_error(
    operation: &str,
) -> impl Fn(Value) -> PersistenceDecodeError + 'static {
    let operation = operation.to_string();
    move |cause: Value| PersistenceDecodeError::from_schema_error(&operation, cause, None)
}

pub type OrchestrationEventStoreError = Box<dyn std::error::Error + Send + Sync>;
pub type OrchestrationCommandReceiptRepositoryError = Box<dyn std::error::Error + Send + Sync>;
pub type ProviderSessionRuntimeRepositoryError = Box<dyn std::error::Error + Send + Sync>;
pub type AuthPairingLinkRepositoryError = Box<dyn std::error::Error + Send + Sync>;
pub type AuthSessionRepositoryError = Box<dyn std::error::Error + Send + Sync>;
pub type PullRequestFilesViewedRepositoryError = Box<dyn std::error::Error + Send + Sync>;
pub type IssueTrackerBindingsRepositoryError = Box<dyn std::error::Error + Send + Sync>;
pub type PullRequestReviewGuideRepositoryError = Box<dyn std::error::Error + Send + Sync>;
pub type ProjectionRepositoryError = Box<dyn std::error::Error + Send + Sync>;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use rusqlite::Connection;

    #[test]
    fn names_a_real_sqlite_condition_without_copying_query_data() {
        let connection = Connection::open_in_memory().unwrap();
        let payload = "sql-private-sentinel";
        connection
            .execute(
                "CREATE TABLE error_test (private_column TEXT PRIMARY KEY)",
                [],
            )
            .unwrap();
        connection
            .execute("INSERT INTO error_test VALUES (?1)", [payload])
            .unwrap();
        let cause = match connection.execute("INSERT INTO error_test VALUES (?1)", [payload]) {
            Err(rusqlite::Error::SqliteFailure(error, _)) => {
                json!({"errcode": error.extended_code, "errstr": "constraint failed"})
            }
            _ => json!({}),
        };
        let error = to_persistence_sql_error("OrchestrationCommandReceiptRepository.upsert:query")(
            cause.clone(),
        );

        assert_eq!(
            error.detail.as_deref(),
            Some("SQLITE(1555) constraint failed")
        );
        assert_eq!(error.cause, Some(cause));
        assert!(!error.message().contains(payload));
        assert!(!error.message().contains("private_column"));
    }

    #[test]
    fn reads_the_condition_through_a_wrapping_driver_error() {
        let driver = json!({"message": "locked", "errcode": 5, "errstr": "database is locked"});
        let cause = json!({"message": "Failed to prepare statement", "cause": driver});
        let error = to_persistence_sql_error("AuthSessionRepository.list:query")(cause);

        assert_eq!(
            error.detail.as_deref(),
            Some("SQLITE(5) database is locked")
        );
    }

    #[test]
    fn maps_schema_errors_without_copying_rejected_payloads_into_diagnostics() {
        let rejected_payload = "runtime-payload-secret-sentinel";
        let cause = json!({
            "_tag": "SchemaError",
            "issue": {
                "_tag": "Pointer",
                "issue": {
                    "_tag": "InvalidType",
                    "expected": "number",
                    "actual": format!("\"{rejected_payload}\"")
                }
            }
        });
        let error = PersistenceDecodeError::from_schema_error(
            "ProviderSessionRuntimeRepository.list:decodeRows",
            cause.clone(),
            None,
        );

        assert_eq!(
            error.operation,
            "ProviderSessionRuntimeRepository.list:decodeRows"
        );
        assert_eq!(error.cause, Some(cause));
        assert!(!error.issue.contains(rejected_payload));
        assert!(!error.message().contains(rejected_payload));
        assert!(error.issue.contains("InvalidType"));
    }

    #[test]
    fn summarizes_all_schema_issue_cases_and_sql_conditions() {
        let issue = json!({
            "_tag": "Composite",
            "issues": [
                {"_tag": "Filter", "issue": {"_tag": "InvalidType"}},
                {"_tag": "Encoding", "issue": {"_tag": "Missing"}},
                {"_tag": "Pointer", "issue": {"_tag": "InvalidType"}},
                {"_tag": "AnyOf", "issues": [{"_tag": "Type"}, {"_tag": "Unexpected"}]}
            ]
        });
        assert_eq!(
            summarize_schema_issue(&issue),
            "Composite(Filter(InvalidType),Encoding(Missing),Pointer(InvalidType),AnyOf(Type,Unexpected))"
        );
        assert_eq!(
            sqlite_condition(&json!({
                "cause": {"cause": {"cause": {"errcode": 1555, "errstr": "constraint failed"}}}
            })),
            Some("SQLITE(1555) constraint failed".to_string())
        );
        assert_eq!(
            sqlite_condition(&json!({
                "cause": {"cause": {"cause": {"cause": {"errcode": 1555, "errstr": "too deep"}}}}
            })),
            None
        );
        assert_eq!(
            describe_sql_cause(&json!({
                "_tag": "SchemaError",
                "issue": {"_tag": "InvalidType"}
            })),
            Some("InvalidType".to_string())
        );
        let decode = to_persistence_decode_error("op")(json!({"issue": {"_tag": "Missing"}}));
        assert_eq!(decode.message(), "Decode error in op: Missing");
        let sql = to_persistence_sql_error("op")(json!({"message": "boom"}));
        assert_eq!(sql.message(), "SQL error in op");
    }
}
