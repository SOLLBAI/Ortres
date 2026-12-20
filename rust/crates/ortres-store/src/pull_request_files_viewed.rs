#![allow(dead_code)]

//! Port of `apps/server/src/persistence/PullRequestFilesViewed.ts`.

use rusqlite::{Connection, params};

use super::errors::{
    PersistenceDecodeError, PersistenceSqlError, PullRequestFilesViewedRepositoryError,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestFilesViewedScope {
    pub provider: String,
    pub host: String,
    pub repository: String,
    pub number: i64,
    pub viewer: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestFileViewedMark {
    pub path: String,
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestFileViewedUpdate {
    pub path: String,
    pub revision: Option<String>,
    pub viewed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetPullRequestFilesViewedInput {
    pub scope: PullRequestFilesViewedScope,
    pub files: Vec<PullRequestFileViewedUpdate>,
    pub viewed_at: String,
}

pub const MAX_FILES_VIEWED_ROWS: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestFilesViewedPage {
    pub files: Vec<PullRequestFileViewedMark>,
    pub truncated: bool,
}

fn sql_error(operation: &str, error: impl ToString) -> PullRequestFilesViewedRepositoryError {
    Box::new(PersistenceSqlError {
        operation: operation.to_owned(),
        detail: Some(error.to_string()),
        correlation: None,
        cause: None,
    })
}

fn decode_error(operation: &str) -> PullRequestFilesViewedRepositoryError {
    Box::new(PersistenceDecodeError::from_schema_error(
        operation,
        serde_json::json!({ "issue": { "_tag": "ParseError" } }),
        None,
    ))
}

/// `toSqlOrDecodeError(sqlOperation, decodeOperation)`.
pub fn to_sql_or_decode_error(
    sql_operation: &str,
    decode_operation: &str,
) -> impl Fn(rusqlite::Error) -> PullRequestFilesViewedRepositoryError + 'static {
    let sql_operation = sql_operation.to_owned();
    let decode_operation = decode_operation.to_owned();
    move |cause| {
        if cause.to_string().to_ascii_lowercase().contains("decode") {
            decode_error(&decode_operation)
        } else {
            sql_error(&sql_operation, cause)
        }
    }
}

pub struct PullRequestFilesViewedRepository<'a> {
    connection: &'a Connection,
}

impl<'a> PullRequestFilesViewedRepository<'a> {
    pub fn new(connection: &'a Connection) -> Self {
        Self { connection }
    }

    pub fn list(
        &self,
        scope: &PullRequestFilesViewedScope,
    ) -> Result<PullRequestFilesViewedPage, PullRequestFilesViewedRepositoryError> {
        let mut statement = self
            .connection
            .prepare(
                r#"
                SELECT
                  path AS "path",
                  revision AS "revision"
                FROM pull_request_files_viewed
                WHERE provider = ?1
                  AND host = ?2
                  AND repository = ?3
                  AND number = ?4
                  AND viewer = ?5
                ORDER BY path
                LIMIT ?6
                "#,
            )
            .map_err(|error| sql_error("listPullRequestFilesViewed", error))?;
        let rows = statement
            .query_map(
                params![
                    scope.provider,
                    scope.host,
                    scope.repository,
                    scope.number,
                    scope.viewer,
                    (MAX_FILES_VIEWED_ROWS + 1) as i64,
                ],
                |row| {
                    Ok(PullRequestFileViewedMark {
                        path: row.get(0)?,
                        revision: row.get(1)?,
                    })
                },
            )
            .map_err(|error| sql_error("listPullRequestFilesViewed", error))?;
        let mut files = Vec::new();
        for row in rows {
            files.push(row.map_err(|error| sql_error("listPullRequestFilesViewed", error))?);
        }
        let truncated = files.len() > MAX_FILES_VIEWED_ROWS;
        files.truncate(MAX_FILES_VIEWED_ROWS);
        Ok(PullRequestFilesViewedPage { files, truncated })
    }

    pub fn set(
        &self,
        input: &SetPullRequestFilesViewedInput,
    ) -> Result<(), PullRequestFilesViewedRepositoryError> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(|error| sql_error("setPullRequestFilesViewed", error))?;
        for file in &input.files {
            if file.viewed {
                transaction
                    .execute(
                        r#"
                        INSERT INTO pull_request_files_viewed (
                          provider,
                          host,
                          repository,
                          number,
                          viewer,
                          path,
                          revision,
                          viewed_at
                        )
                        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                        ON CONFLICT (provider, host, repository, number, viewer, path)
                        DO UPDATE SET revision = excluded.revision, viewed_at = excluded.viewed_at
                        "#,
                        params![
                            input.scope.provider,
                            input.scope.host,
                            input.scope.repository,
                            input.scope.number,
                            input.scope.viewer,
                            file.path,
                            file.revision,
                            input.viewed_at,
                        ],
                    )
                    .map_err(|error| sql_error("setPullRequestFilesViewed", error))?;
            } else {
                transaction
                    .execute(
                        r#"
                        DELETE FROM pull_request_files_viewed
                        WHERE provider = ?1
                          AND host = ?2
                          AND repository = ?3
                          AND number = ?4
                          AND viewer = ?5
                          AND path = ?6
                        "#,
                        params![
                            input.scope.provider,
                            input.scope.host,
                            input.scope.repository,
                            input.scope.number,
                            input.scope.viewer,
                            file.path,
                        ],
                    )
                    .map_err(|error| sql_error("setPullRequestFilesViewed", error))?;
            }
        }
        transaction
            .commit()
            .map_err(|error| sql_error("setPullRequestFilesViewed", error))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn repository() -> Connection {
        let connection = Connection::open_in_memory().expect("open db");
        connection
            .execute_batch(
                "CREATE TABLE pull_request_files_viewed (
                    provider TEXT NOT NULL,
                    host TEXT NOT NULL,
                    repository TEXT NOT NULL,
                    number INTEGER NOT NULL,
                    viewer TEXT NOT NULL,
                    path TEXT NOT NULL,
                    revision TEXT,
                    viewed_at TEXT NOT NULL,
                    PRIMARY KEY (provider, host, repository, number, viewer, path)
                );",
            )
            .expect("schema");
        connection
    }

    fn scope() -> PullRequestFilesViewedScope {
        PullRequestFilesViewedScope {
            provider: "github".to_owned(),
            host: "github.com".to_owned(),
            repository: "acme/app".to_owned(),
            number: 7,
            viewer: "viewer-1".to_owned(),
        }
    }

    #[test]
    fn list_returns_marks_ordered_by_path_for_the_scope() {
        let connection = repository();
        let repo = PullRequestFilesViewedRepository::new(&connection);
        repo.set(&SetPullRequestFilesViewedInput {
            scope: scope(),
            files: vec![
                PullRequestFileViewedUpdate {
                    path: "b.ts".to_owned(),
                    revision: Some("rev-b".to_owned()),
                    viewed: true,
                },
                PullRequestFileViewedUpdate {
                    path: "a.ts".to_owned(),
                    revision: Some("".to_owned()),
                    viewed: true,
                },
            ],
            viewed_at: "2026-01-01T00:00:00.000Z".to_owned(),
        })
        .expect("set");
        let page = repo.list(&scope()).expect("list");
        assert!(!page.truncated);
        assert_eq!(
            page.files,
            vec![
                PullRequestFileViewedMark {
                    path: "a.ts".to_owned(),
                    revision: Some(String::new()),
                },
                PullRequestFileViewedMark {
                    path: "b.ts".to_owned(),
                    revision: Some("rev-b".to_owned()),
                },
            ]
        );
    }

    #[test]
    fn set_updates_existing_marks_and_deletes_unviewed_paths() {
        let connection = repository();
        let repo = PullRequestFilesViewedRepository::new(&connection);
        repo.set(&SetPullRequestFilesViewedInput {
            scope: scope(),
            files: vec![PullRequestFileViewedUpdate {
                path: "a.ts".to_owned(),
                revision: None,
                viewed: true,
            }],
            viewed_at: "t1".to_owned(),
        })
        .expect("set");
        repo.set(&SetPullRequestFilesViewedInput {
            scope: scope(),
            files: vec![PullRequestFileViewedUpdate {
                path: "a.ts".to_owned(),
                revision: Some("rev-2".to_owned()),
                viewed: true,
            }],
            viewed_at: "t2".to_owned(),
        })
        .expect("update");
        let page = repo.list(&scope()).expect("list");
        assert_eq!(
            page.files,
            vec![PullRequestFileViewedMark {
                path: "a.ts".to_owned(),
                revision: Some("rev-2".to_owned()),
            }]
        );
        repo.set(&SetPullRequestFilesViewedInput {
            scope: scope(),
            files: vec![PullRequestFileViewedUpdate {
                path: "a.ts".to_owned(),
                revision: None,
                viewed: false,
            }],
            viewed_at: "t3".to_owned(),
        })
        .expect("delete");
        assert!(repo.list(&scope()).expect("list").files.is_empty());
        let viewed_at: String = connection
            .query_row(
                "SELECT viewed_at FROM pull_request_files_viewed LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .err()
            .map(|_| "gone".to_owned())
            .unwrap_or_default();
        assert_eq!(viewed_at, "gone");
    }

    #[test]
    fn list_truncates_after_the_row_limit() {
        let connection = repository();
        let repo = PullRequestFilesViewedRepository::new(&connection);
        let files: Vec<PullRequestFileViewedUpdate> = (0..=MAX_FILES_VIEWED_ROWS)
            .map(|index| PullRequestFileViewedUpdate {
                path: format!("file-{index:04}.ts"),
                revision: None,
                viewed: true,
            })
            .collect();
        repo.set(&SetPullRequestFilesViewedInput {
            scope: scope(),
            files,
            viewed_at: "t".to_owned(),
        })
        .expect("set");
        let page = repo.list(&scope()).expect("list");
        assert!(page.truncated);
        assert_eq!(page.files.len(), MAX_FILES_VIEWED_ROWS);
    }
}
