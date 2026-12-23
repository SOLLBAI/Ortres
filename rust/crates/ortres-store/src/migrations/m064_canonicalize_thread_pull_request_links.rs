use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::legacy_thread_pull_request_key::legacy_thread_pull_request_key;
use super::sql_steps::text;
use crate::payload_scalars::{positive_int, trimmed_non_empty};
use ortres_shared::js_json::{parse, stringify};

const PAGE_SIZE: usize = 500;

/// `linksJson`: the one link of a `ThreadLinkedPullRequest` as an array of `ThreadPullRequestLink`.
fn links_json(linked_pull_request_json: &str, linked_at: &str) -> Result<String, String> {
    let linked = parse(linked_pull_request_json)
        .ok_or_else(|| "linkedPullRequest is not valid JSON".to_owned())?;
    let filled = |key: &str| {
        linked
            .get(key)
            .and_then(trimmed_non_empty)
            .ok_or_else(|| format!("linkedPullRequest.{key} is not a non-empty string"))
    };
    filled("projectId")?;
    let repository = filled("repository")?;
    let number = linked
        .get("number")
        .and_then(positive_int)
        .ok_or_else(|| "linkedPullRequest.number is not a positive integer".to_owned())?;
    let url = filled("url")?;
    let key = legacy_thread_pull_request_key(&repository, number as f64, &url);
    let links: Value = json!([{
        "host": key.host,
        "repository": key.repository,
        "number": number,
        "url": url,
        "source": "manual",
        "linkedAt": linked_at,
        "snapshot": null,
        "stack": null,
    }]);
    stringify(&links).map_err(|error| error.to_string())
}

pub fn run(conn: &Connection) -> Result<(), String> {
    let mut after_thread_id = String::new();
    loop {
        let rows = conn
            .prepare(
                r"
      SELECT thread_id, json_extract(payload_json, '$.linkedPullRequest') AS linked_pull_request_json,
        updated_at
      FROM orchestration_v2_projection_threads
      WHERE thread_id > ?1
        AND json_valid(payload_json)
        AND json_type(payload_json, '$.pullRequests') IS NULL
        AND json_type(payload_json, '$.linkedPullRequest') = 'object'
      ORDER BY thread_id
      LIMIT ?2
    ",
            )
            .map_err(text)?
            .query_map(params![after_thread_id, PAGE_SIZE as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(text)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(text)?;
        for (thread_id, linked_pull_request_json, updated_at) in &rows {
            let pull_requests = links_json(linked_pull_request_json, updated_at)?;
            conn.execute(
                r"
        UPDATE orchestration_v2_projection_threads
        SET payload_json = json_set(payload_json, '$.pullRequests', json(?1))
        WHERE thread_id = ?2
      ",
                params![pull_requests, thread_id],
            )
            .map_err(text)?;
        }
        match rows.into_iter().nth(PAGE_SIZE - 1) {
            Some((last, _, _)) => after_thread_id = last,
            None => break,
        }
    }

    // Normalize the source events too, so rebuilding projections cannot restore the old shape.
    let mut after_sequence = 0;
    loop {
        let rows = conn
            .prepare(
                r"
      SELECT sequence, json_extract(payload_json, '$.linkedPullRequest') AS linked_pull_request_json,
        json_extract(payload_json, '$.updatedAt') AS updated_at
      FROM orchestration_events
      WHERE sequence > ?1
        AND application_event_version = 2 AND aggregate_kind = 'thread'
        AND event_type LIKE 'thread.%'
        AND json_valid(payload_json)
        AND json_type(payload_json, '$.pullRequests') IS NULL
        AND json_type(payload_json, '$.linkedPullRequest') = 'object'
      ORDER BY sequence
      LIMIT ?2
    ",
            )
            .map_err(text)?
            .query_map(params![after_sequence, PAGE_SIZE as i64], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(text)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(text)?;
        for (sequence, linked_pull_request_json, updated_at) in &rows {
            let pull_requests = links_json(linked_pull_request_json, updated_at)?;
            conn.execute(
                r"
        UPDATE orchestration_events
        SET payload_json = json_set(payload_json, '$.pullRequests', json(?1))
        WHERE sequence = ?2
      ",
                params![pull_requests, sequence],
            )
            .map_err(text)?;
        }
        match rows.get(PAGE_SIZE - 1) {
            Some((last, _, _)) => after_sequence = *last,
            None => break,
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::fixture_001_065::{database_at, migrate_to, parsed, rebuild_threads, rows};
    use pretty_assertions::assert_eq;
    use rusqlite::{Connection, params};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    const UPDATED_AT: &str = "2026-09-01T00:00:00.000Z";

    fn linked(number: i64, repository: &str, url: &str) -> Value {
        json!({ "projectId": "project-1", "repository": repository, "number": number, "url": url })
    }

    fn thread(id: &str) -> Value {
        json!({
            "id": id,
            "projectId": "project-1",
            "title": id,
            "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "createdBy": "user",
            "creationSource": "web",
            "branch": null,
            "worktreePath": null,
            "activeProviderThreadId": null,
            "lineage": { "parentThreadId": null, "relationshipToParent": null, "rootThreadId": id },
            "forkedFrom": null,
            "createdAt": UPDATED_AT,
            "updatedAt": UPDATED_AT,
            "archivedAt": null,
            "deletedAt": null,
        })
    }

    fn insert_thread(conn: &Connection, id: &str, payload: &str) {
        conn.execute(
            r"
          INSERT INTO orchestration_v2_projection_threads (
            thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
            created_at, updated_at, payload_json
          ) VALUES (?1, 'project-1', ?1, 'codex', 'full-access', 'default', ?2, ?2, ?3)
        ",
            params![id, UPDATED_AT, payload],
        )
        .unwrap();
    }

    fn insert_event(conn: &Connection, id: &str, payload: &str, version: i64) {
        conn.execute(
            r"
          INSERT INTO orchestration_events (
            event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at,
            actor_kind, payload_json, metadata_json, application_event_version
          ) VALUES ('event:' || ?1, 'thread', ?1, 0, 'thread.created', ?2, 'user', ?3, '{}', ?4)
        ",
            params![id, UPDATED_AT, payload, version],
        )
        .unwrap();
    }

    fn payloads(conn: &Connection, sql: &str) -> BTreeMap<String, Value> {
        rows(conn, sql)
            .iter()
            .map(|row| {
                (
                    row["id"].as_str().unwrap().to_owned(),
                    parsed(&row["payload_json"]),
                )
            })
            .collect()
    }

    // `listLinkedPullRequestThreads` is in ortresd, so this reads the keys its query compares.
    #[test]
    fn migrates_single_links_once_preserves_arrays_and_keeps_links_after_a_rebuild() {
        let conn = database_at(63);
        let github = "https://github.com/acme/web/pull/42";
        let current_link = json!({
            "host": "github.com",
            "repository": "acme/web",
            "number": 43,
            "url": "https://github.com/acme/web/pull/43",
            "source": "agent",
            "linkedAt": UPDATED_AT,
            "snapshot": null,
            "stack": null,
        });
        let mut fixtures = vec![
            ("github".to_owned(), linked(42, "Acme/Web", github), None),
            (
                "forgejo".to_owned(),
                linked(
                    42,
                    "Acme/Web",
                    "http://forge.example:3000/acme/web/pulls/42",
                ),
                None,
            ),
            (
                "azure".to_owned(),
                linked(
                    42,
                    "project/_git/web",
                    "https://dev.azure.com/org/project/_git/web/pullrequest/42",
                ),
                None,
            ),
            (
                "empty".to_owned(),
                linked(42, "Acme/Web", github),
                Some(json!([])),
            ),
            (
                "current".to_owned(),
                linked(42, "Acme/Web", github),
                Some(json!([current_link])),
            ),
            ("unlinked".to_owned(), Value::Null, None),
        ];
        fixtures.extend((0..501).map(|index| {
            let link = linked(9000, "Acme/Web", "https://github.com/acme/web/pull/9000");
            (format!("page-{index:03}"), link, None)
        }));
        for (id, link, pull_requests) in fixtures {
            let mut fixture = thread(&id);
            fixture["linkedPullRequest"] = link;
            if let Some(pull_requests) = pull_requests {
                fixture["pullRequests"] = pull_requests;
            }
            insert_thread(&conn, &id, &fixture.to_string());
            insert_event(&conn, &id, &fixture.to_string(), 2);
        }
        let v1_payload = json!({ "linkedPullRequest": linked(42, "Acme/Web", github) }).to_string();
        insert_event(&conn, "v1", &v1_payload, 1);
        insert_thread(&conn, "damaged", "");
        insert_event(&conn, "damaged", "", 2);

        assert_eq!(
            migrate_to(&conn, 64),
            [(64, "CanonicalizeThreadPullRequestLinks".to_owned())]
        );
        assert_eq!(
            rows(
                &conn,
                "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id = 'damaged'"
            ),
            [json!({ "payload_json": "" })]
        );
        assert_eq!(
            rows(
                &conn,
                "SELECT payload_json FROM orchestration_events WHERE event_id = 'event:damaged'"
            ),
            [json!({ "payload_json": "" })]
        );
        conn.execute_batch(
            "DELETE FROM orchestration_v2_projection_threads WHERE thread_id = 'damaged';
             DELETE FROM orchestration_events WHERE event_id = 'event:damaged';",
        )
        .unwrap();
        assert_eq!(migrate_to(&conn, 64), []);

        let migrated = payloads(
            &conn,
            "SELECT thread_id AS id, payload_json FROM orchestration_v2_projection_threads",
        );
        let link = |id: &str| &migrated[id]["pullRequests"][0];
        assert_eq!(
            migrated["github"]["pullRequests"],
            json!([{
                "host": "github.com",
                "repository": "acme/web",
                "number": 42,
                "url": github,
                "source": "manual",
                "linkedAt": UPDATED_AT,
                "snapshot": null,
                "stack": null,
            }])
        );
        assert_eq!(link("forgejo")["host"], "forge.example:3000");
        assert_eq!(link("azure")["host"], "dev.azure.com");
        assert_eq!(link("azure")["repository"], "org/project/_git/web");
        assert_eq!(migrated["empty"]["pullRequests"], json!([]));
        assert_eq!(migrated["current"]["pullRequests"], json!([current_link]));
        assert_eq!(migrated["unlinked"].get("pullRequests"), None);
        assert_eq!(link("page-500")["number"], 9000);
        assert_eq!(migrated.len(), 507);
        assert!(
            migrated
                .values()
                .all(|value| value["updatedAt"] == UPDATED_AT)
        );

        let events = payloads(
            &conn,
            "SELECT stream_id AS id, payload_json FROM orchestration_events WHERE application_event_version = 2",
        );
        assert_eq!(events, migrated);
        assert_eq!(
            rows(
                &conn,
                "SELECT payload_json FROM orchestration_events WHERE event_id = 'event:v1'"
            ),
            [json!({ "payload_json": v1_payload })]
        );

        rebuild_threads(&conn);
        for (host, repository, id) in [
            ("github.com", "acme/web", "github"),
            ("forge.example:3000", "acme/web", "forgejo"),
            ("dev.azure.com", "org/project/_git/web", "azure"),
        ] {
            let threads: Vec<String> = conn
                .prepare(
                    "SELECT t.thread_id FROM orchestration_v2_projection_threads AS t
                     JOIN json_each(t.payload_json, '$.pullRequests') AS link
                     WHERE json_extract(link.value, '$.number') = 42
                       AND json_extract(link.value, '$.host') = ?1
                       AND json_extract(link.value, '$.repository') = ?2",
                )
                .unwrap()
                .query_map([host, repository], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(threads, [id]);
        }
    }
}
