#![allow(dead_code)]

//! Port of `apps/server/src/persistence/PullRequestReviewGuides.ts`.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::errors::{
    PersistenceDecodeError, PersistenceSqlError, PullRequestReviewGuideRepositoryError,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadPullRequestKey {
    pub host: String,
    pub repository: String,
    pub number: i64,
}

/// `GuideRow`.
#[derive(Debug, Clone, PartialEq)]
pub struct GuideRow {
    pub guide: Value,
}

fn sql_error(operation: &str, error: rusqlite::Error) -> PullRequestReviewGuideRepositoryError {
    Box::new(PersistenceSqlError {
        operation: operation.to_owned(),
        detail: Some(error.to_string()),
        correlation: None,
        cause: None,
    })
}

fn decode_error(operation: &str, cause: &str) -> PullRequestReviewGuideRepositoryError {
    Box::new(PersistenceDecodeError::from_schema_error(
        operation,
        serde_json::json!({ "issue": { "_tag": "ParseError", "message": cause } }),
        None,
    ))
}

pub struct PullRequestReviewGuideRepository<'a> {
    connection: &'a Connection,
}

impl<'a> PullRequestReviewGuideRepository<'a> {
    pub fn new(connection: &'a Connection) -> Self {
        Self { connection }
    }

    pub fn get(
        &self,
        key: &ThreadPullRequestKey,
    ) -> Result<Option<Value>, PullRequestReviewGuideRepositoryError> {
        let raw: Option<String> = self
            .connection
            .query_row(
                r#"
                SELECT guide_json AS "guide"
                FROM pull_request_review_guides
                WHERE host = ?1 AND repository = ?2 AND number = ?3
                "#,
                params![key.host, key.repository, key.number],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| sql_error("getPullRequestReviewGuide", error))?;
        match raw {
            None => Ok(None),
            Some(raw) => serde_json::from_str::<Value>(&raw)
                .map(Some)
                .map_err(|error| decode_error("PullRequestReviewGuide", &error.to_string())),
        }
    }

    pub fn put(
        &self,
        key: &ThreadPullRequestKey,
        guide: &Value,
    ) -> Result<(), PullRequestReviewGuideRepositoryError> {
        let guide_json = serde_json::to_string(guide)
            .map_err(|error| decode_error("PullRequestReviewGuide", &error.to_string()))?;
        self.connection
            .execute(
                r#"
                INSERT INTO pull_request_review_guides (host, repository, number, guide_json)
                VALUES (?1, ?2, ?3, ?4)
                ON CONFLICT (host, repository, number)
                DO UPDATE SET guide_json = excluded.guide_json
                "#,
                params![key.host, key.repository, key.number, guide_json],
            )
            .map_err(|error| sql_error("putPullRequestReviewGuide", error))?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn repository() -> Connection {
        let connection = Connection::open_in_memory().expect("open db");
        connection
            .execute_batch(
                "CREATE TABLE pull_request_review_guides (
                    host TEXT NOT NULL,
                    repository TEXT NOT NULL,
                    number INTEGER NOT NULL,
                    guide_json TEXT NOT NULL,
                    PRIMARY KEY (host, repository, number)
                );",
            )
            .expect("schema");
        connection
    }

    fn key() -> ThreadPullRequestKey {
        ThreadPullRequestKey {
            host: "github.com".to_owned(),
            repository: "acme/app".to_owned(),
            number: 42,
        }
    }

    #[test]
    fn returns_none_for_a_missing_guide() {
        let connection = repository();
        let repo = PullRequestReviewGuideRepository::new(&connection);
        assert_eq!(repo.get(&key()).expect("get"), None);
    }

    #[test]
    fn puts_and_replaces_a_guide_row() {
        let connection = repository();
        let repo = PullRequestReviewGuideRepository::new(&connection);
        let first = json!({"version": 1, "sections": []});
        repo.put(&key(), &first).expect("put");
        assert_eq!(repo.get(&key()).expect("get"), Some(first));
        let second = json!({"version": 2, "sections": [{"title": "Summary"}]});
        repo.put(&key(), &second).expect("update");
        assert_eq!(repo.get(&key()).expect("get"), Some(second));
    }

    #[test]
    fn reports_a_decode_error_for_damaged_guide_json() {
        let connection = repository();
        connection
            .execute(
                "INSERT INTO pull_request_review_guides VALUES ('github.com', 'acme/app', 42, 'invalid')",
                [],
            )
            .expect("insert");
        let repo = PullRequestReviewGuideRepository::new(&connection);
        let error = repo.get(&key()).expect_err("decode error");
        assert!(
            error
                .to_string()
                .contains("Decode error in PullRequestReviewGuide")
        );
    }
}
