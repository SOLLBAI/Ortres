use rusqlite::{Connection, params};
use serde_json::Value;

use super::legacy_thread_pull_request_key::legacy_thread_pull_request_key;
use super::sql_steps::{execute, text};
use crate::payload_scalars::js_trim;
use ortres_shared::js_json::parse;

struct LegacyLinkedPullRequest {
    repository: String,
    number: f64,
    url: String,
}

fn parse_legacy_linked_pull_request(json: &str) -> Option<LegacyLinkedPullRequest> {
    let value = parse(json)?;
    let filled = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !js_trim(text).is_empty())
            .map(str::to_owned)
    };
    let number = value.get("number")?.as_f64()?;
    if number.fract() != 0.0 || number < 1.0 {
        return None;
    }
    Some(LegacyLinkedPullRequest {
        repository: filled("repository")?,
        number,
        url: filled("url")?,
    })
}

pub fn run(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE TABLE IF NOT EXISTS projection_thread_pull_requests (
      thread_id TEXT NOT NULL,
      host TEXT NOT NULL,
      repository TEXT NOT NULL,
      number INTEGER NOT NULL,
      url TEXT NOT NULL,
      source TEXT NOT NULL,
      linked_at TEXT NOT NULL,
      snapshot_json TEXT,
      stack_json TEXT,
      PRIMARY KEY (thread_id, host, repository, number)
    )
  ",
    )?;
    execute(
        conn,
        r"
    CREATE INDEX IF NOT EXISTS idx_projection_thread_pull_requests_pr
    ON projection_thread_pull_requests(host, repository, number)
  ",
    )?;

    let legacy_rows = conn
        .prepare(
            r#"
    SELECT
      thread_id AS "threadId",
      updated_at AS "updatedAt",
      linked_pull_request_json AS "linkedPullRequestJson"
    FROM projection_threads
    WHERE linked_pull_request_json IS NOT NULL
  "#,
        )
        .map_err(text)?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(text)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(text)?;
    for (thread_id, updated_at, linked_pull_request_json) in legacy_rows {
        let Some(linked) = parse_legacy_linked_pull_request(&linked_pull_request_json) else {
            continue;
        };
        let key = legacy_thread_pull_request_key(&linked.repository, linked.number, &linked.url);
        conn.execute(
            r"
      INSERT OR IGNORE INTO projection_thread_pull_requests (
        thread_id,
        host,
        repository,
        number,
        url,
        source,
        linked_at,
        snapshot_json,
        stack_json
      )
      VALUES (
        ?1,
        ?2,
        ?3,
        ?4,
        ?5,
        'manual',
        ?6,
        NULL,
        NULL
      )
    ",
            params![
                thread_id,
                key.host,
                key.repository,
                linked.number,
                linked.url,
                updated_at
            ],
        )
        .map_err(text)?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::fixture_001_065::{database_at, migrate_to, names, rows};
    use pretty_assertions::assert_eq;
    use rusqlite::params;
    use serde_json::json;

    #[test]
    fn creates_the_link_table_and_backfills_legacy_single_links() {
        let conn = database_at(49);
        conn.execute_batch(
            r"
        INSERT INTO projection_projects (
          project_id,
          title,
          workspace_root,
          scripts_json,
          created_at,
          updated_at,
          deleted_at
        )
        VALUES (
          'project-1',
          'Project 1',
          '/tmp/project-1',
          '[]',
          '2026-03-01T00:00:00.000Z',
          '2026-03-01T00:00:00.000Z',
          NULL
        )
      ",
        )
        .unwrap();
        conn.execute_batch(r#"
        INSERT INTO projection_threads (
          thread_id,
          project_id,
          title,
          model_selection_json,
          linked_pull_request_json,
          created_at,
          updated_at
        )
        VALUES
          (
            'thread-github',
            'project-1',
            'GitHub link',
            '{"instanceId":"codex","model":"gpt-5.4"}',
            '{"projectId":"project-1","repository":"PingDotGG/T3Code","number":42,"url":"https://GitHub.com/pingdotgg/t3code/pull/42"}',
            '2026-03-01T00:00:01.000Z',
            '2026-03-02T00:00:00.000Z'
          ),
          (
            'thread-bad-url',
            'project-1',
            'Unparseable URL',
            '{"instanceId":"codex","model":"gpt-5.4"}',
            '{"projectId":"project-1","repository":"acme/widgets","number":7,"url":"not a url"}',
            '2026-03-01T00:00:02.000Z',
            '2026-03-03T00:00:00.000Z'
          ),
          (
            'thread-malformed',
            'project-1',
            'Malformed JSON',
            '{"instanceId":"codex","model":"gpt-5.4"}',
            '{"repository":"acme/widgets"}',
            '2026-03-01T00:00:03.000Z',
            '2026-03-04T00:00:00.000Z'
          ),
          (
            'thread-unlinked',
            'project-1',
            'No link',
            '{"instanceId":"codex","model":"gpt-5.4"}',
            NULL,
            '2026-03-01T00:00:04.000Z',
            '2026-03-05T00:00:00.000Z'
          )
      "#).unwrap();
        migrate_to(&conn, 50);
        assert_eq!(
            rows(
                &conn,
                r#"
        SELECT
          thread_id AS "threadId",
          host,
          repository,
          number,
          url,
          source,
          linked_at AS "linkedAt",
          snapshot_json AS "snapshotJson",
          stack_json AS "stackJson"
        FROM projection_thread_pull_requests
        ORDER BY thread_id ASC
      "#
            ),
            [
                json!({
                    "threadId": "thread-bad-url",
                    "host": "unknown",
                    "repository": "acme/widgets",
                    "number": 7,
                    "url": "not a url",
                    "source": "manual",
                    "linkedAt": "2026-03-03T00:00:00.000Z",
                    "snapshotJson": null,
                    "stackJson": null,
                }),
                json!({
                    "threadId": "thread-github",
                    "host": "github.com",
                    "repository": "pingdotgg/t3code",
                    "number": 42,
                    "url": "https://GitHub.com/pingdotgg/t3code/pull/42",
                    "source": "manual",
                    "linkedAt": "2026-03-02T00:00:00.000Z",
                    "snapshotJson": null,
                    "stackJson": null,
                }),
            ]
        );
        assert!(
            names(
                &conn,
                r"
        PRAGMA table_info(projection_threads)
      "
            )
            .contains(&"linked_pull_request_json".to_owned())
        );
        assert!(
            names(
                &conn,
                r"
        PRAGMA index_list(projection_thread_pull_requests)
      "
            )
            .contains(&"idx_projection_thread_pull_requests_pr".to_owned())
        );
    }

    #[test]
    fn keeps_legacy_azure_repositories_distinct_across_organizations() {
        let conn = database_at(49);
        for organization in ["org-a", "org-b"] {
            let linked = json!({
                "projectId": organization,
                "repository": "web",
                "number": 7,
                "url": format!("https://dev.azure.com/{organization}/project/_git/web/pullrequest/7"),
            });
            conn.execute(
                r#"
          INSERT INTO projection_threads (thread_id, project_id, title, model_selection_json, linked_pull_request_json, created_at, updated_at)
          VALUES (?1, ?1, 'Azure', '{"instanceId":"codex","model":"gpt-5.4"}', ?2,
            '2026-03-01T00:00:00.000Z', '2026-03-01T00:00:00.000Z')
        "#,
                params![organization, linked.to_string()],
            )
            .unwrap();
        }
        migrate_to(&conn, 50);
        assert_eq!(
            rows(
                &conn,
                "SELECT host, repository, number FROM projection_thread_pull_requests ORDER BY repository"
            ),
            [
                json!({ "host": "dev.azure.com", "repository": "org-a/project/_git/web", "number": 7 }),
                json!({ "host": "dev.azure.com", "repository": "org-b/project/_git/web", "number": 7 }),
            ]
        );
    }
}
