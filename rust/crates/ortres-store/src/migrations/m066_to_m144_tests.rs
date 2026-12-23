//! Ports of the `Migrations/NNN_*.test.ts` files from 066 on. Some TS tests still name the ids their
//! migration had before it was renumbered; these use the ids in the manifest.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeMap;

use ortres_shared::assistant_citations::{AssistantCitation, serialize_assistant_citation};
use ortres_shared::composer_context_references::ATTACHMENT_ONLY_BOOTSTRAP_PROMPT;
use pretty_assertions::assert_eq;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, Params, params};
use serde_json::{Value, json};

use super::fixture_001_065::rebuild_threads;
use super::m069_thread_message_search::rebuild_message_search;
use super::{RunMigrationsOptions, run_migration_module, run_migrations};
use crate::issue_tracker_bindings::IssueTrackerBindingsRepository;
use crate::payload_scalars::{format_iso_millis, iso_millis};
use crate::thread_payload::decode_thread_payload;

fn migrate(conn: &Connection, through: Option<i64>) -> Vec<(i64, String)> {
    let options = RunMigrationsOptions {
        to_migration_inclusive: through,
    };
    run_migrations(conn, options, &run_migration_module, &mut |_| {}).unwrap()
}

fn at(id: i64) -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    migrate(&conn, Some(id));
    conn
}

fn rows(conn: &Connection, sql: &str) -> Vec<Vec<Sql>> {
    let mut statement = conn.prepare(sql).unwrap();
    let columns = statement.column_count();
    statement
        .query_map([], |row| (0..columns).map(|index| row.get(index)).collect())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn strings(conn: &Connection, sql: &str, values: impl Params) -> Vec<String> {
    conn.prepare(sql)
        .unwrap()
        .query_map(values, |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn s(value: &str) -> Sql {
    Sql::Text(value.to_owned())
}

fn ran(id: i64, name: &str) -> Vec<(i64, String)> {
    vec![(id, name.to_owned())]
}

fn thread_payloads(conn: &Connection) -> BTreeMap<String, String> {
    conn.prepare("SELECT thread_id, payload_json FROM orchestration_v2_projection_threads")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn thread(id: &str, created_at: &str) -> Value {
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
        "createdAt": created_at,
        "updatedAt": created_at,
        "archivedAt": null,
        "deletedAt": null,
    })
}

fn insert_thread(conn: &Connection, payload: &Value) {
    let field = |key: &str| payload[key].as_str().unwrap().to_owned();
    conn.execute(
        "INSERT INTO orchestration_v2_projection_threads (
            thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
            created_at, updated_at, payload_json
        ) VALUES (?1, 'project-1', ?1, 'codex', 'full-access', 'default', ?2, ?3, ?4)",
        params![
            field("id"),
            field("createdAt"),
            field("updatedAt"),
            payload.to_string()
        ],
    )
    .unwrap();
}

mod m066 {
    use super::*;
    use pretty_assertions::assert_eq;

    const CREATED_AT: &str = "2026-03-01T00:00:00.000Z";
    const SWEPT_AT: &str = "2026-09-04T13:33:00.000Z";
    const USER_MESSAGE_AT: &str = "2026-04-01T00:00:00.000Z";
    const FINISHED_AT: &str = "2026-06-01T00:05:00.000Z";
    const MANUAL_AT: &str = "2026-10-01T00:00:00.000Z";
    const STOPPED_AT: &str = "2026-06-03T00:00:00.000Z";

    fn plus_seconds(iso: &str, seconds: i64) -> String {
        format_iso_millis(iso_millis(iso).unwrap() + seconds * 1000)
    }

    struct Event<'a> {
        application_version: i64,
        actor: &'a str,
        app_version: Option<&'a str>,
    }

    const CLIENT: Event<'static> = Event {
        application_version: 1,
        actor: "client",
        app_version: Some("0.0.37"),
    };
    const SERVER: Event<'static> = Event {
        actor: "server",
        ..CLIENT
    };
    const V2: Event<'static> = Event {
        application_version: 2,
        ..CLIENT
    };

    fn insert_event(
        conn: &Connection,
        event: &Event<'_>,
        thread_id: &str,
        event_type: &str,
        occurred_at: &str,
        payload: &Value,
    ) {
        let version: i64 = conn
            .query_row("SELECT COUNT(*) FROM orchestration_events", [], |row| {
                row.get(0)
            })
            .unwrap();
        conn.execute(
            "INSERT INTO orchestration_events (
                event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at,
                command_id, actor_kind, payload_json, metadata_json, application_event_version
            ) VALUES (?1, 'thread', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                format!("event-{version}"),
                thread_id,
                version,
                event_type,
                occurred_at,
                format!("command-{version}"),
                event.actor,
                payload.to_string(),
                json!({ "origin": { "appVersion": event.app_version } }).to_string(),
                event.application_version,
            ],
        )
        .unwrap();
    }

    fn insert_settlement(conn: &Connection, id: &str, at: &str, event: &Event<'_>) {
        conn.execute(
            r#"INSERT INTO projection_threads (
                thread_id, project_id, title, model_selection_json, created_at, updated_at,
                settled_override, settled_at
            ) VALUES (?1, 'project-1', ?1, '{"instanceId":"codex","model":"gpt-5.4"}', ?2, ?3,
                'settled', ?3)"#,
            params![id, CREATED_AT, at],
        )
        .unwrap();
        let payload = json!({ "threadId": id, "settledAt": at, "updatedAt": at });
        insert_event(conn, event, id, "thread.settled", at, &payload);
    }

    fn session(status: &str, active_turn_id: Option<&str>, updated_at: &str) -> Value {
        json!({ "session": {
            "status": status, "activeTurnId": active_turn_id, "updatedAt": updated_at
        } })
    }

    #[test]
    fn repairs_only_sweep_stamps_preserves_overrides_and_survives_a_v2_rebuild() {
        let conn = at(64);
        assert_eq!(
            rows(
                &conn,
                "SELECT name FROM sqlite_master WHERE name = 'projection_turns'"
            ),
            Vec::<Vec<Sql>>::new()
        );

        // A finished turn must come from retained events after 063 drops projection_turns.
        for (at, status, active_turn_id) in [
            ("2026-06-01T00:00:00.000Z", "running", Some("turn-1")),
            (FINISHED_AT, "ready", None),
            (STOPPED_AT, "stopped", None),
        ] {
            let payload = session(status, active_turn_id, at);
            insert_event(
                &conn,
                &SERVER,
                "sweep-2",
                "thread.session-set",
                at,
                &payload,
            );
            if status == "running" {
                for _ in 0..500 {
                    insert_event(
                        &conn,
                        &SERVER,
                        "sweep-2",
                        "thread.turn-start-requested",
                        "invalid",
                        &json!({ "createdAt": "invalid" }),
                    );
                }
            }
        }
        for index in 0..10 {
            insert_settlement(
                &conn,
                &format!("sweep-{index}"),
                &plus_seconds(SWEPT_AT, index * 2),
                &Event {
                    app_version: Some(&format!("0.0.{}", 35 + index % 4)),
                    ..CLIENT
                },
            );
        }
        // Completed or reverted turns must not be finished again by an idle restart.
        for (id, event_type, at, payload) in [
            (
                "sweep-5",
                "thread.message-sent",
                USER_MESSAGE_AT,
                json!({
                    "turnId": "finished", "role": "assistant", "streaming": true,
                    "createdAt": USER_MESSAGE_AT,
                }),
            ),
            (
                "sweep-5",
                "thread.message-sent",
                FINISHED_AT,
                json!({
                    "turnId": "finished", "role": "assistant", "streaming": false,
                    "createdAt": USER_MESSAGE_AT, "updatedAt": FINISHED_AT,
                }),
            ),
            (
                "sweep-6",
                "thread.session-set",
                "invalid",
                session("running", Some("invalid-start"), "invalid"),
            ),
            (
                "sweep-6",
                "thread.session-set",
                FINISHED_AT,
                session("ready", None, "invalid"),
            ),
            (
                "sweep-7",
                "thread.session-set",
                USER_MESSAGE_AT,
                session("running", Some("discarded"), USER_MESSAGE_AT),
            ),
            (
                "sweep-7",
                "thread.reverted",
                FINISHED_AT,
                json!({ "turnCount": 0 }),
            ),
        ] {
            insert_event(&conn, &SERVER, id, event_type, at, &payload);
        }
        for id in ["sweep-5", "sweep-6", "sweep-7"] {
            insert_event(
                &conn,
                &SERVER,
                id,
                "thread.session-set",
                STOPPED_AT,
                &session("stopped", None, STOPPED_AT),
            );
        }
        conn.execute(
            "INSERT INTO projection_thread_messages (
                message_id, thread_id, role, text, is_streaming, created_at, updated_at
            ) VALUES
                ('before', 'sweep-0', 'user', 'Prompt', 0, ?1, ?1),
                ('after', 'sweep-0', 'user', 'Later prompt', 0, ?2, ?2)",
            [USER_MESSAGE_AT, MANUAL_AT],
        )
        .unwrap();
        insert_event(
            &conn,
            &SERVER,
            "sweep-2",
            "thread.turn-start-requested",
            MANUAL_AT,
            &json!({ "threadId": "sweep-2", "createdAt": MANUAL_AT }),
        );
        conn.execute(
            "UPDATE projection_threads SET settled_at = ?1 WHERE thread_id = 'sweep-3'",
            [MANUAL_AT],
        )
        .unwrap();
        conn.execute(
            "UPDATE projection_threads SET settled_override = 'active', settled_at = NULL
            WHERE thread_id = 'sweep-4'",
            [],
        )
        .unwrap();

        // This manual settle is within two minutes, but outside the sweep's 30-second gap.
        insert_settlement(&conn, "manual", &plus_seconds(SWEPT_AT, 18 + 45), &CLIENT);
        // Ten events for nine distinct threads must not qualify.
        for index in 0..9 {
            insert_settlement(
                &conn,
                &format!("small-{index}"),
                &plus_seconds("2026-09-03T00:00:00.000Z", index * 2),
                &CLIENT,
            );
        }
        let repeated_at = "2026-09-03T00:00:18.000Z";
        insert_event(
            &conn,
            &CLIENT,
            "small-8",
            "thread.settled",
            repeated_at,
            &json!({ "settledAt": repeated_at }),
        );
        conn.execute(
            "UPDATE projection_threads SET settled_at = ?1 WHERE thread_id = 'small-8'",
            [repeated_at],
        )
        .unwrap();
        for index in 0..10 {
            insert_settlement(
                &conn,
                &format!("spread-{index}"),
                &plus_seconds("2026-09-03T01:00:00.000Z", index * 15),
                &CLIENT,
            );
            insert_settlement(
                &conn,
                &format!("late-{index}"),
                &plus_seconds("2026-09-05T00:00:00.000Z", index * 2),
                &CLIENT,
            );
        }
        for (id, app_version) in [("wrong-version", Some("0.0.40")), ("missing-version", None)] {
            let event = Event {
                app_version,
                ..CLIENT
            };
            insert_settlement(&conn, id, SWEPT_AT, &event);
        }
        insert_settlement(&conn, "server", SWEPT_AT, &SERVER);
        insert_settlement(&conn, "different-stamp", SWEPT_AT, &CLIENT);
        conn.execute(
            "UPDATE orchestration_events
            SET payload_json = json_set(payload_json, '$.settledAt', ?1)
            WHERE stream_id = 'different-stamp'",
            [CREATED_AT],
        )
        .unwrap();
        let untouched = "SELECT * FROM projection_threads WHERE thread_id NOT LIKE 'sweep-%' ORDER BY thread_id";
        let untouched_before = rows(&conn, untouched);

        for index in [0, 2, 3, 4] {
            let id = format!("sweep-{index}");
            let bad_stamp = plus_seconds(SWEPT_AT, index * 2);
            let mut created = thread(&id, CREATED_AT);
            created["updatedAt"] = json!(bad_stamp);
            created["settledOverride"] = json!("settled");
            created["settledAt"] = json!(bad_stamp);
            insert_event(&conn, &V2, &id, "thread.created", &bad_stamp, &created);
            let mut current = created.clone();
            if index == 4 {
                current["settledOverride"] = json!("active");
                insert_event(
                    &conn,
                    &V2,
                    &id,
                    "thread.metadata-updated",
                    &bad_stamp,
                    &current,
                );
                current["settledAt"] = Value::Null;
            } else if index == 3 {
                current["settledAt"] = json!(MANUAL_AT);
            }
            if index != 2 {
                insert_event(
                    &conn,
                    &V2,
                    &id,
                    "thread.metadata-updated",
                    MANUAL_AT,
                    &current,
                );
            }
            insert_thread(&conn, &current);
        }
        let v1_history = "SELECT * FROM orchestration_events
            WHERE application_event_version = 1 ORDER BY sequence";
        let v1_before = rows(&conn, v1_history);
        let overrides = "SELECT * FROM orchestration_events
            WHERE application_event_version = 2 AND event_type = 'thread.metadata-updated'
              AND stream_id IN ('sweep-3', 'sweep-4') ORDER BY sequence";
        let overrides_before = rows(&conn, overrides);

        migrate(&conn, Some(66));
        let legacy = rows(
            &conn,
            "SELECT thread_id, settled_override, settled_at FROM projection_threads
            WHERE thread_id LIKE 'sweep-%' ORDER BY thread_id",
        );
        let expected: Vec<Vec<Sql>> = [
            Some(USER_MESSAGE_AT),
            Some(CREATED_AT),
            Some(FINISHED_AT),
            Some(MANUAL_AT),
            None,
            Some(FINISHED_AT),
            Some(FINISHED_AT),
            Some(USER_MESSAGE_AT),
            Some(CREATED_AT),
            Some(CREATED_AT),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, settled_at)| {
            vec![
                s(&format!("sweep-{index}")),
                s(if index == 4 { "active" } else { "settled" }),
                settled_at.map_or(Sql::Null, s),
            ]
        })
        .collect();
        assert_eq!(legacy, expected);
        assert_eq!(rows(&conn, untouched), untouched_before);
        assert_eq!(rows(&conn, v1_history), v1_before);
        assert_eq!(rows(&conn, overrides), overrides_before);
        let imported: Vec<Vec<Sql>> = [0, 2, 3, 4]
            .into_iter()
            .map(|index: usize| {
                let mut row = legacy[index].clone();
                row.push(row[0].clone());
                row
            })
            .collect();
        let imported_rows = "SELECT thread_id,
              json_extract(payload_json, '$.settledOverride') AS settled_override,
              json_extract(payload_json, '$.settledAt') AS settled_at,
              json_extract(payload_json, '$.title') AS title
            FROM orchestration_v2_projection_threads ORDER BY thread_id";
        assert_eq!(rows(&conn, imported_rows), imported);
        let snapshot = || {
            [
                "SELECT * FROM projection_threads ORDER BY thread_id",
                "SELECT * FROM orchestration_v2_projection_threads ORDER BY thread_id",
                "SELECT * FROM orchestration_events ORDER BY sequence",
            ]
            .map(|sql| rows(&conn, sql))
        };
        let repaired = snapshot();
        assert_eq!(migrate(&conn, Some(66)), []);
        run_migration_module(66, &conn).unwrap();
        assert_eq!(snapshot(), repaired);
        rebuild_threads(&conn);
        assert_eq!(rows(&conn, imported_rows), imported);
    }
}

mod m069 {
    use super::*;
    use pretty_assertions::assert_eq;

    fn insert(
        conn: &Connection,
        id: &str,
        role: &str,
        streaming: i64,
        text: &str,
        created_by: Option<&str>,
    ) {
        let mut payload = json!({ "text": text });
        if let Some(created_by) = created_by {
            payload["createdBy"] = json!(created_by);
        }
        conn.execute(
            "INSERT INTO orchestration_v2_projection_messages (
                message_id, thread_id, run_id, node_id, role, streaming, created_at, updated_at,
                payload_json
            ) VALUES (?1, 'thread-1', NULL, NULL, ?2, ?3,
                '2026-09-01T00:00:00.000Z', '2026-09-01T00:00:00.000Z', ?4)",
            params![id, role, streaming, payload.to_string()],
        )
        .unwrap();
    }

    #[test]
    fn backfills_what_users_wrote_and_agents_answered_then_follows_deletes() {
        let conn = at(68);
        let (user, agent) = (Some("user"), Some("agent"));
        insert(&conn, "user", "user", 0, "needle from the user", user);
        insert(
            &conn,
            "assistant",
            "assistant",
            0,
            "needle from the agent",
            agent,
        );
        insert(
            &conn,
            "streaming",
            "assistant",
            1,
            "needle still streaming",
            agent,
        );
        insert(
            &conn,
            "system",
            "system",
            0,
            "needle in a system prompt",
            agent,
        );
        insert(
            &conn,
            "notice",
            "user",
            0,
            "needle in a pull request update",
            agent,
        );
        // Older rows carry no author; they were the user's.
        insert(
            &conn,
            "legacy",
            "user",
            0,
            "needle from before authors",
            None,
        );

        migrate(&conn, None);

        let indexed = || {
            strings(
                &conn,
                "SELECT messages.message_id
                FROM orchestration_v2_message_search AS search
                INNER JOIN orchestration_v2_projection_messages AS messages
                  ON messages.rowid = search.rowid
                WHERE orchestration_v2_message_search MATCH '\"needle\"'
                ORDER BY messages.message_id",
                [],
            )
        };
        assert_eq!(indexed(), ["assistant", "legacy", "user"]);

        conn.execute(
            "DELETE FROM orchestration_v2_projection_messages WHERE message_id = 'user'",
            [],
        )
        .unwrap();
        assert_eq!(indexed(), ["assistant", "legacy"]);
    }

    fn keeps_normal_messages_and_excludes_placeholders(path: &str) {
        let backfilled = path == "backfilled";
        let conn = at(if backfilled { 68 } else { 73 });
        if !backfilled {
            // Pre-upgrade triggers indexed user text even when it was an attachment placeholder.
            conn.execute_batch(
                "DROP TRIGGER orchestration_v2_message_search_insert;
                DROP TRIGGER orchestration_v2_message_search_update;
                CREATE TRIGGER orchestration_v2_message_search_insert
                AFTER INSERT ON orchestration_v2_projection_messages
                BEGIN
                  INSERT INTO orchestration_v2_message_search (rowid, text)
                  VALUES (new.rowid, json_extract(new.payload_json, '$.text'));
                END;
                CREATE TRIGGER orchestration_v2_message_search_update
                AFTER UPDATE OF payload_json ON orchestration_v2_projection_messages
                BEGIN
                  DELETE FROM orchestration_v2_message_search WHERE rowid = old.rowid;
                  INSERT INTO orchestration_v2_message_search (rowid, text)
                  VALUES (new.rowid, json_extract(new.payload_json, '$.text'));
                END;",
            )
            .unwrap();
            if path != "rebuilt" {
                migrate(&conn, None);
            }
        }
        let prompt = ATTACHMENT_ONLY_BOOTSTRAP_PROMPT;
        let normal = [
            "normal context".to_owned(),
            prompt.to_lowercase(),
            format!("Ultrathink:\n{}", prompt.to_lowercase()),
            format!("quoted {prompt}"),
            format!("Ultrathink:\n{prompt} extra"),
            format!(" {prompt}"),
            format!("Ultrathink:\u{85}{prompt}"),
        ];
        let placeholders = [
            "",
            " ",
            "\n",
            "\t\r\n",
            "\u{b}\u{c}",
            "\u{a0}",
            "\u{1680}",
            "\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}",
            "\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}",
        ]
        .map(|whitespace| format!("uLtRaThInK:{whitespace}{prompt}"));
        let texts = normal
            .iter()
            .cloned()
            .chain([prompt.to_owned()])
            .chain(placeholders);
        for (index, text) in texts.enumerate() {
            let id = index.to_string();
            if path == "updated" {
                insert(&conn, &id, "user", 0, "normal context", None);
                conn.execute(
                    "UPDATE orchestration_v2_projection_messages SET payload_json = ?1
                    WHERE message_id = ?2",
                    params![json!({ "text": text, "createdBy": "user" }).to_string(), id],
                )
                .unwrap();
            } else {
                insert(&conn, &id, "user", 0, &text, Some("user"));
            }
        }
        migrate(&conn, backfilled.then_some(69));
        if path == "rebuilt" {
            rebuild_message_search(&conn).unwrap();
        }
        let indexed = strings(
            &conn,
            "SELECT messages.message_id
            FROM orchestration_v2_message_search AS search
            INNER JOIN orchestration_v2_projection_messages AS messages
              ON messages.rowid = search.rowid
            ORDER BY messages.rowid",
            [],
        );
        let expected: Vec<String> = (0..normal.len()).map(|index| index.to_string()).collect();
        assert_eq!(indexed, expected, "{path}");
    }

    #[test]
    fn keeps_normal_messages_indexed_and_excludes_inserted_placeholders() {
        keeps_normal_messages_and_excludes_placeholders("inserted");
    }

    #[test]
    fn keeps_normal_messages_indexed_and_excludes_updated_placeholders() {
        keeps_normal_messages_and_excludes_placeholders("updated");
    }

    #[test]
    fn keeps_normal_messages_indexed_and_excludes_backfilled_placeholders() {
        keeps_normal_messages_and_excludes_placeholders("backfilled");
    }

    #[test]
    fn keeps_normal_messages_indexed_and_excludes_rebuilt_placeholders() {
        keeps_normal_messages_and_excludes_placeholders("rebuilt");
    }
}

#[test]
fn m075_backfills_delivery_state_without_failing_on_an_unreadable_payload() {
    let conn = at(74);
    let delivered = json!({ "completionDelivery": { "state": "delivered" } }).to_string();
    for (id, payload) in [("delivered", delivered.as_str()), ("unreadable", "")] {
        conn.execute(
            "INSERT INTO orchestration_v2_projection_subagents (
                subagent_id, thread_id, parent_node_id, provider, origin, status, updated_at,
                payload_json
            ) VALUES (?1, 'thread-1', 'node-1', 'codex', 'delegated', 'cancelled',
                '2026-09-01T00:00:00.000Z', ?2)",
            [id, payload],
        )
        .unwrap();
    }

    migrate(&conn, Some(75));
    assert_eq!(
        rows(
            &conn,
            "SELECT subagent_id, completion_delivery_state, payload_json
            FROM orchestration_v2_projection_subagents ORDER BY subagent_id"
        ),
        [
            vec![s("delivered"), s("delivered"), s(&delivered)],
            vec![s("unreadable"), Sql::Null, s("")],
        ]
    );
}

#[test]
fn m077_canonicalizes_boolean_settled_overrides_so_recovery_can_decode_them() {
    let created_at = "2026-09-01T00:00:00.000Z";
    let conn = at(76);
    for (id, settled_override) in [
        ("true", Some(json!(true))),
        ("false", Some(json!(false))),
        ("settled", Some(json!("settled"))),
        ("active", Some(json!("active"))),
        ("null", Some(Value::Null)),
        ("absent", None),
    ] {
        let mut payload = thread(id, created_at);
        payload["settledAt"] = if settled_override == Some(json!(true)) {
            json!(created_at)
        } else {
            Value::Null
        };
        if let Some(settled_override) = settled_override {
            payload["settledOverride"] = settled_override;
        }
        insert_thread(&conn, &payload);
    }
    let before = thread_payloads(&conn);

    migrate(&conn, Some(77));
    let after = thread_payloads(&conn);
    for id in ["settled", "active", "null", "absent"] {
        assert_eq!(after[id], before[id]);
    }
    assert_eq!(
        rows(
            &conn,
            "SELECT thread_id,
              json_type(payload_json, '$.settledOverride') AS type,
              json_extract(payload_json, '$.settledOverride') AS settled_override,
              json_extract(payload_json, '$.settledAt') AS settled_at
            FROM orchestration_v2_projection_threads WHERE thread_id IN ('true', 'false')
            ORDER BY thread_id"
        ),
        [
            vec![s("false"), s("null"), Sql::Null, Sql::Null],
            vec![s("true"), s("text"), s("settled"), s(created_at)],
        ]
    );
    let decoded = decode_thread_payload(&after["true"]).unwrap();
    assert_eq!(decoded["settledOverride"], "settled");
}

/// From `Migrations.test.ts`.
#[test]
fn m078_drops_the_unused_correlation_index_and_keeps_correlation_values() {
    let conn = at(54);
    conn.execute_batch(
        "INSERT INTO orchestration_events (
          event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at,
          command_id, causation_event_id, correlation_id, actor_kind, payload_json, metadata_json
        )
        VALUES (
          'event-1', 'thread', 'thread-1', 0, 'thread.created', '2026-01-01T00:00:00.000Z',
          'command-1', NULL, 'correlation-1', 'client', '{}', '{}'
        )",
    )
    .unwrap();

    migrate(&conn, None);

    let indexes = strings(
        &conn,
        "SELECT name FROM sqlite_master
        WHERE type = 'index' AND tbl_name = 'orchestration_events' AND sql IS NOT NULL",
        [],
    );
    let has = |name: &str| indexes.iter().any(|index| index == name);
    assert!(!has("idx_orch_events_correlation_id"));
    for kept in [
        "idx_orch_events_stream_version",
        "idx_orch_events_stream_sequence",
        "idx_orch_events_command_id",
        "idx_orchestration_events_agent_stream_sequence",
    ] {
        assert!(has(kept), "{kept}");
    }
    assert_eq!(
        strings(
            &conn,
            "SELECT correlation_id FROM orchestration_events WHERE event_id = 'event-1'",
            []
        ),
        ["correlation-1"]
    );
}

#[test]
fn m103_backfills_readable_text_only_for_messages_whose_citations_read_differently() {
    let citation = AssistantCitation {
        version: 1,
        environment_id: "environment:local".to_owned(),
        thread_id: "thread:quoted".to_owned(),
        message_id: "quoted-answer".to_owned(),
        text: "A lighthouse guides ships safely through the darkness.".to_owned(),
        comment: Some("what are you talking about".to_owned()),
        start: 0,
        end: 54,
        prefix: "beacon01".to_owned(),
        suffix: "harbor".to_owned(),
    };
    let quote = serialize_assistant_citation(&citation);
    let accented = serialize_assistant_citation(&AssistantCitation {
        text: "The kittiwake's résumé".to_owned(),
        comment: None,
        end: 22,
        prefix: String::new(),
        suffix: String::new(),
        ..citation
    });
    let readable = "A lighthouse guides ships safely through the darkness.\nComment: what are you talking about";

    let conn = at(82);
    let insert = |id: &str, text: Value| {
        conn.execute(
            "INSERT INTO orchestration_v2_projection_messages (
                message_id, thread_id, role, streaming, created_at, updated_at, payload_json
            ) VALUES (?1, 'thread:quote', 'user', 0, '2026-10-01T00:00:00.000Z',
                '2026-10-01T00:00:00.000Z', ?2)",
            params![id, json!({ "text": text }).to_string()],
        )
        .unwrap();
    };
    insert("quoted", json!(format!("{quote} quiet silver lantern")));
    insert("plain", json!("quiet silver lantern"));
    insert(
        "invalid",
        json!("[Assistant quote](t3-citation://v1/not-a-citation)"),
    );
    insert("unreadable", json!(20_261_001));
    insert("accented", json!(accented));
    for index in 0..501 {
        insert(&format!("page-{index:03}"), json!(quote));
    }

    assert_eq!(
        migrate(&conn, Some(103)),
        ran(103, "ProjectionMessageSearchText")
    );
    let search_text = |id: &str| -> Option<String> {
        conn.query_row(
            "SELECT search_text FROM orchestration_v2_projection_messages WHERE message_id = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert_eq!(
        search_text("quoted"),
        Some(format!("{readable} quiet silver lantern"))
    );
    assert_eq!(search_text("plain"), None);
    assert_eq!(search_text("invalid"), None);
    assert_eq!(search_text("unreadable"), None);
    assert_eq!(search_text("page-000").as_deref(), Some(readable));
    assert_eq!(search_text("page-500").as_deref(), Some(readable));

    // Messages indexed as stored are indexed again as they read.
    let indexed = |phrase: &str| {
        strings(
            &conn,
            "SELECT messages.message_id
            FROM orchestration_v2_message_search AS search
            INNER JOIN orchestration_v2_projection_messages AS messages
              ON messages.rowid = search.rowid
            WHERE orchestration_v2_message_search MATCH ?1",
            [phrase],
        )
    };
    assert_eq!(indexed("\"résumé\""), ["accented"]);
    assert_eq!(indexed("\"kittiwake's\""), ["accented"]);
    assert_eq!(indexed("\"beacon01\""), Vec::<String>::new());
    assert_eq!(indexed("\"what are you talking about\"").len(), 502);
}

fn upsert_turn_item(conn: &Connection, id: &str, thread_id: &str, run_id: Option<&str>) {
    conn.execute(
        "INSERT INTO orchestration_v2_projection_turn_items (
            turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json
        ) VALUES (?1, ?2, ?3, 1, 'assistant_message', 'completed', '2026-10-29T00:00:00.000Z', '{}')
        ON CONFLICT(turn_item_id) DO UPDATE SET
          thread_id = excluded.thread_id,
          run_id = excluded.run_id,
          status = excluded.status",
        params![id, thread_id, run_id],
    )
    .unwrap();
}

#[test]
fn m107_backfills_item_counts_then_follows_upserts_moves_and_deletes() {
    let conn = at(106);
    upsert_turn_item(&conn, "runless-1", "thread-1", None);
    upsert_turn_item(&conn, "runless-2", "thread-1", None);
    upsert_turn_item(&conn, "run-1", "thread-1", Some("run-1"));

    migrate(&conn, None);

    let counts = || {
        rows(
            &conn,
            "SELECT thread_id, run_key, item_count
            FROM orchestration_v2_projection_turn_item_counts
            ORDER BY thread_id, run_key",
        )
    };
    let count = |thread_id: &str, run_key: &str, item_count: i64| {
        vec![s(thread_id), s(run_key), Sql::Integer(item_count)]
    };
    assert_eq!(
        counts(),
        [count("thread-1", "", 2), count("thread-1", "run-1", 1)]
    );

    upsert_turn_item(&conn, "run-1", "thread-1", Some("run-1"));
    upsert_turn_item(&conn, "run-2", "thread-2", Some("run-2"));
    upsert_turn_item(&conn, "runless-2", "thread-1", Some("run-1"));
    assert_eq!(
        counts(),
        [
            count("thread-1", "", 1),
            count("thread-1", "run-1", 2),
            count("thread-2", "run-2", 1),
        ]
    );

    conn.execute(
        "DELETE FROM orchestration_v2_projection_turn_items WHERE thread_id = 'thread-1'",
        [],
    )
    .unwrap();
    assert_eq!(counts(), [count("thread-2", "run-2", 1)]);
}

fn insert_malformed_user_message(conn: &Connection, id: &str) {
    conn.execute(
        "INSERT INTO orchestration_v2_projection_turn_items (
            turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json
        ) VALUES (?1, 'thread-1', 'run-1', 1, 'user_message', 'completed',
            '2026-11-14T00:00:00.000Z', '{not json')",
        [id],
    )
    .unwrap();
}

#[test]
fn m108_keeps_a_user_message_with_a_malformed_payload_migratable_and_writable() {
    let conn = at(107);
    insert_malformed_user_message(&conn, "before-86");

    migrate(&conn, None);
    insert_malformed_user_message(&conn, "after-86");

    assert_eq!(
        strings(
            &conn,
            "SELECT turn_item_id FROM orchestration_v2_projection_turn_items ORDER BY turn_item_id",
            []
        ),
        ["after-86", "before-86"]
    );
}

#[test]
fn m114_re_guards_the_index_on_a_database_that_ran_the_unguarded_migration() {
    let conn = at(113);
    conn.execute_batch(
        "DROP INDEX orchestration_v2_projection_turn_items_queued_input_idx;
        CREATE INDEX orchestration_v2_projection_turn_items_queued_input_idx
        ON orchestration_v2_projection_turn_items(run_id)
        WHERE type = 'user_message' AND json_extract(payload_json, '$.inputIntent') = 'queued_turn'",
    )
    .unwrap();

    migrate(&conn, None);
    insert_malformed_user_message(&conn, "malformed");
}

#[test]
fn m109_marks_projects_with_a_recorded_title_update_as_renamed() {
    let conn = at(108);
    for (project_id, payload) in [
        ("renamed", json!({ "title": "repo" })),
        ("untouched", json!({ "autoPull": true })),
    ] {
        conn.execute(
            "INSERT INTO projection_projects
                (project_id, title, workspace_root, scripts_json, created_at, updated_at)
            VALUES (?1, 'repo', '/tmp/' || ?1, '[]', '2026-10-01', '2026-10-01')",
            [project_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO orchestration_events
                (event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at,
                 actor_kind, payload_json, metadata_json, application_event_version)
            VALUES (?1, 'project', ?1, 1, 'project.meta-updated', '2026-10-01', 'client', ?2,
                '{}', 2)",
            params![project_id, payload.to_string()],
        )
        .unwrap();
    }
    // Builds of this change before renumbering already added the column.
    conn.execute_batch(
        "ALTER TABLE projection_projects ADD COLUMN has_custom_title INTEGER NOT NULL DEFAULT 0",
    )
    .unwrap();
    migrate(&conn, None);
    assert_eq!(
        rows(
            &conn,
            "SELECT project_id, has_custom_title FROM projection_projects ORDER BY project_id"
        ),
        [
            vec![s("renamed"), Sql::Integer(1)],
            vec![s("untouched"), Sql::Integer(0)],
        ]
    );
}

// Without the index a payload that is not JSON fails no write; with it, it must fail none either.
#[test]
fn m116_migrates_over_a_message_whose_payload_is_not_json_and_takes_one_after_it() {
    let conn = at(115);
    let insert = |id: &str, ordinal: i64, kind: &str, payload: &str| {
        conn.execute(
            "INSERT INTO orchestration_v2_projection_turn_items (
                turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json
            ) VALUES (?1, 'thread-a', NULL, ?2, ?3, 'completed', '2026-11-01T00:00:00.000Z', ?4)",
            params![id, ordinal, kind, payload],
        )
        .unwrap();
    };
    insert("bad-1", 1, "assistant_message", "{not json");
    insert("ok-1", 2, "user_message", r#"{"messageId":"m1"}"#);

    assert_eq!(
        migrate(&conn, Some(116)),
        ran(116, "TurnItemMessageOrdinalIndex")
    );
    insert("bad-2", 3, "user_message", "{not json");
    insert("ok-2", 4, "assistant_message", r#"{"messageId":"m1"}"#);
    conn.execute(
        "UPDATE orchestration_v2_projection_turn_items SET payload_json = '{still not json'
        WHERE turn_item_id = 'ok-2'",
        [],
    )
    .unwrap();

    assert_eq!(
        rows(
            &conn,
            "SELECT json_extract(payload_json, '$.messageId') AS message_id, MIN(ordinal) AS ordinal
            FROM orchestration_v2_projection_turn_items
            WHERE thread_id = 'thread-a' AND type IN ('user_message', 'assistant_message')
              AND json_valid(payload_json)
            GROUP BY json_extract(payload_json, '$.messageId')
            ORDER BY message_id"
        ),
        [vec![s("m1"), Sql::Integer(2)]]
    );
}

#[test]
fn m117_flags_existing_dynamic_tools_whose_output_renders_inline() {
    let conn = at(116);
    let dynamic = "dynamic_tool";
    let items = [
        (
            "delegate",
            dynamic,
            json!({ "toolName": "mcp__t3_code__delegate_task" }),
            1_i64,
        ),
        (
            "html",
            dynamic,
            json!({ "toolName": "x", "output": { "htmlRender": {} } }),
            1,
        ),
        (
            "mcp-app",
            dynamic,
            json!({ "toolName": "x", "output": { "t3McpApp": {} } }),
            1,
        ),
        (
            "image",
            dynamic,
            json!({ "toolName": "view_image", "viewedImagePath": "/a.png" }),
            1,
        ),
        (
            "send",
            dynamic,
            json!({ "toolName": "mcp__t3-code__send_to_user" }),
            1,
        ),
        (
            "sent",
            dynamic,
            json!({ "toolName": "execute", "output": r#"{"sentMessage":"Hi"}"# }),
            1,
        ),
        (
            "plain",
            dynamic,
            json!({ "toolName": "mcp__docs__search", "output": "ok" }),
            0,
        ),
        (
            "command",
            "command_execution",
            json!({ "output": "htmlRender" }),
            0,
        ),
    ];
    for (id, kind, payload, _) in &items {
        let mut payload = payload.clone();
        payload["type"] = json!(kind);
        conn.execute(
            "INSERT INTO orchestration_v2_projection_turn_items (
                turn_item_id, thread_id, ordinal, type, status, updated_at, payload_json
            ) VALUES (?1, 'thread-1', 0, ?2, 'completed', '2026-11-01T00:00:00.000Z', ?3)",
            params![id, kind, payload.to_string()],
        )
        .unwrap();
    }

    migrate(&conn, Some(117));
    for (id, _, _, inline) in &items {
        let flagged: i64 = conn
            .query_row(
                "SELECT inline_work_output FROM orchestration_v2_projection_turn_items
                WHERE turn_item_id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(flagged, *inline, "{id}");
    }
}

#[test]
fn m118_clears_title_markers_that_no_pending_or_running_title_job_will_complete() {
    let created_at = "2026-10-05T08:45:02.809Z";
    let conn = at(117);
    let insert = |id: &str, title_regeneration: Option<Value>, parent: Option<&str>| {
        let mut payload = thread(id, created_at);
        if let Some(parent) = parent {
            payload["createdBy"] = json!("agent");
            payload["lineage"] = json!({
                "parentThreadId": parent, "relationshipToParent": "subagent", "rootThreadId": parent
            });
        }
        if let Some(title_regeneration) = title_regeneration {
            payload["titleRegeneration"] = title_regeneration;
        }
        insert_thread(&conn, &payload);
    };
    let insert_title_job = |thread_id: &str, command_id: &str, status: &str| {
        conn.execute(
            "INSERT INTO orchestration_v2_effect_outbox (
                effect_id, command_id, thread_id, effect_type, payload_json, status,
                available_at, created_at, updated_at
            ) VALUES (?1, ?2, ?3, 'thread-title.generate', '{}', ?4, ?5, ?5, ?5)",
            params![
                format!("effect:{command_id}:{thread_id}"),
                command_id,
                thread_id,
                status,
                created_at
            ],
        )
        .unwrap();
    };
    let marker =
        |request_id: &str| Some(json!({ "requestId": request_id, "startedAt": created_at }));

    // A subagent copied its parent's marker, and only the parent had a title job.
    insert("parent", Some(Value::Null), None);
    insert_title_job("parent", "parent:initial-message", "succeeded");
    insert("subagent", marker("parent:initial-message"), Some("parent"));
    // A subagent whose parent's title job is still queued has no job of its own either.
    insert("queued-parent", marker("queued:initial-message"), None);
    insert_title_job("queued-parent", "queued:initial-message", "pending");
    insert(
        "queued-subagent",
        marker("queued:initial-message"),
        Some("queued-parent"),
    );
    // Jobs that finished without clearing the marker will not run again.
    insert("failed-job", marker("failed:regenerate"), None);
    insert_title_job("failed-job", "failed:regenerate", "failed");
    insert("cancelled-job", marker("cancelled:regenerate"), None);
    insert_title_job("cancelled-job", "cancelled:regenerate", "cancelled");
    // A live job for an older request cannot clear a newer marker.
    insert("superseded-job", marker("new:regenerate"), None);
    insert_title_job("superseded-job", "old:regenerate", "running");
    // Live jobs still complete their own marker.
    insert("running-job", marker("running:regenerate"), None);
    insert_title_job("running-job", "running:regenerate", "running");
    insert("absent", None, None);

    let before = thread_payloads(&conn);
    migrate(&conn, Some(118));
    let after = thread_payloads(&conn);
    for id in ["parent", "queued-parent", "running-job", "absent"] {
        assert_eq!(after[id], before[id]);
    }
    assert_eq!(
        rows(
            &conn,
            "SELECT thread_id, json_type(payload_json, '$.titleRegeneration') AS type
            FROM orchestration_v2_projection_threads
            WHERE thread_id NOT IN ('parent', 'queued-parent', 'running-job', 'absent')
            ORDER BY thread_id"
        ),
        [
            "cancelled-job",
            "failed-job",
            "queued-subagent",
            "subagent",
            "superseded-job"
        ]
        .map(|id| vec![s(id), s("null")])
    );
    let subagent = decode_thread_payload(&after["subagent"]).unwrap();
    assert_eq!(subagent["titleRegeneration"], Value::Null);
    assert_eq!(subagent["title"], "subagent");
}

#[test]
fn m124_matches_a_recount_of_items_without_a_run_or_with_an_existing_run() {
    let conn = at(123);
    let insert_run = |run_id: &str, thread_id: &str| {
        conn.execute(
            "INSERT INTO orchestration_v2_projection_runs (
                run_id, thread_id, ordinal, provider, status, requested_at, payload_json
            ) VALUES (?1, ?2,
                (SELECT COUNT(*) FROM orchestration_v2_projection_runs WHERE thread_id = ?2),
                'codex', 'completed', '2026-11-19T00:00:00.000Z', '{}')",
            [run_id, thread_id],
        )
        .unwrap();
    };
    let assert_totals = |expected: &[(&str, i64)]| {
        let actual = rows(
            &conn,
            "SELECT thread_id, item_count FROM orchestration_v2_projection_thread_item_counts
            ORDER BY thread_id",
        );
        let recount = rows(
            &conn,
            "SELECT item.thread_id, COUNT(*) AS item_count
            FROM orchestration_v2_projection_turn_items item
            WHERE item.run_id IS NULL
              OR EXISTS (
                SELECT 1 FROM orchestration_v2_projection_runs run WHERE run.run_id = item.run_id
              )
            GROUP BY item.thread_id
            ORDER BY item.thread_id",
        );
        assert_eq!(actual, recount);
        let expected: Vec<Vec<Sql>> = expected
            .iter()
            .map(|(thread_id, count)| vec![s(thread_id), Sql::Integer(*count)])
            .collect();
        assert_eq!(actual, expected);
    };

    insert_run("run-1", "thread-1");
    upsert_turn_item(&conn, "runless", "thread-1", None);
    upsert_turn_item(&conn, "run-1:a", "thread-1", Some("run-1"));
    upsert_turn_item(&conn, "late:a", "thread-1", Some("run-late"));
    migrate(&conn, None);
    assert_totals(&[("thread-1", 2)]);

    upsert_turn_item(&conn, "run-1:b", "thread-1", Some("run-1"));
    upsert_turn_item(&conn, "late:b", "thread-2", Some("run-late"));
    assert_totals(&[("thread-1", 3)]);

    insert_run("run-late", "thread-1");
    assert_totals(&[("thread-1", 4), ("thread-2", 1)]);

    upsert_turn_item(&conn, "run-1:b", "thread-2", None);
    upsert_turn_item(&conn, "late:a", "thread-1", Some("run-missing"));
    assert_totals(&[("thread-1", 2), ("thread-2", 2)]);

    conn.execute_batch(
        "DELETE FROM orchestration_v2_projection_runs WHERE run_id = 'run-late';
        DELETE FROM orchestration_v2_projection_turn_items WHERE turn_item_id = 'run-1:b';",
    )
    .unwrap();
    assert_totals(&[("thread-1", 2)]);

    conn.execute_batch(
        "DELETE FROM orchestration_v2_projection_turn_items WHERE thread_id = 'thread-1'",
    )
    .unwrap();
    assert_totals(&[]);
}

#[test]
fn m126_keeps_a_one_team_binding_and_saves_and_replaces_extra_teams() {
    let conn = at(125);
    conn.execute_batch(
        "INSERT INTO issue_tracker_bindings VALUES ('web', 'linear', 'ENG', '2026-11-21')",
    )
    .unwrap();
    migrate(&conn, None);
    let bindings = IssueTrackerBindingsRepository::new(&conn);
    let read = || {
        bindings
            .list(Some("web"))
            .map_err(|error| error.to_string())
    };
    let is = |binding: &Value| -> Result<Vec<(String, Value)>, String> {
        Ok(vec![("web".to_owned(), binding.clone())])
    };
    let binding = json!({ "tracker": "linear", "scope": "ENG" });
    assert_eq!(read(), is(&binding));
    let multi = json!({ "tracker": "linear", "scope": "ENG", "additionalScopes": ["OPS", "DOCS"] });
    assert!(bindings.set("web", Some(&multi), "2026-11-21").is_ok());
    assert_eq!(read(), is(&multi));
    assert!(bindings.set("web", Some(&binding), "2026-11-21").is_ok());
    assert_eq!(read(), is(&binding));
    conn.execute_batch(
        "INSERT INTO issue_tracker_bindings (project_id, tracker, scope, updated_at, additional_scopes)
        VALUES ('other', 'linear', 'OPS', '2026-11-21', 'invalid')",
    )
    .unwrap();
    assert_eq!(read(), is(&binding));
    assert!(bindings.list(None).is_err());
}

const TASK_NOW: &str = "2026-12-02T00:00:00.000Z";

fn insert_task(conn: &Connection, id: &str, status: &str, completed_at: Option<&str>) {
    conn.execute(
        "INSERT INTO agent_tasks (
            task_id, project_id, title, description, status, priority, phase, sort_index,
            dependencies_json, artifacts_json, criteria_json, created_at, completed_at,
            updated_at, created_by_json, updated_by_json
        ) VALUES (?1, 'project-1', ?1, '', ?2, 'medium', 'implementation', 0, '[]', '[]', '[]',
            ?3, ?4, ?3, '{}', '{}')",
        params![id, status, TASK_NOW, completed_at],
    )
    .unwrap();
}

#[test]
fn m141_migrates_removed_statuses_and_records_the_move() {
    let conn = at(140);
    insert_task(&conn, "backlog-task", "backlog", None);
    insert_task(&conn, "completed-task", "completed", Some(TASK_NOW));
    insert_task(&conn, "completed-undated", "completed", None);
    insert_task(&conn, "todo-task", "todo", None);
    insert_task(&conn, "blocked-task", "blocked", None);

    assert_eq!(migrate(&conn, Some(141)), ran(141, "AgentTaskStatuses"));
    // Running again is a no-op, so a database that already migrated is stable.
    assert_eq!(migrate(&conn, Some(141)), []);

    // No task was dropped: five rows in, five rows out.
    assert_eq!(
        rows(
            &conn,
            "SELECT task_id, status FROM agent_tasks ORDER BY task_id"
        ),
        [
            ["backlog-task", "todo"],
            ["blocked-task", "blocked"],
            ["completed-task", "cancelled"],
            ["completed-undated", "cancelled"],
            ["todo-task", "todo"],
        ]
        .map(|row| row.map(s).to_vec())
    );

    let to_do = "Moved to To do; the backlog status was removed.";
    let cancelled = "Moved to Cancelled; the completed status was removed.";
    let actor = r#"{"type":"system","label":"migration"}"#;
    assert_eq!(
        rows(
            &conn,
            "SELECT task_id, status, message, actor_json FROM agent_task_updates ORDER BY task_id"
        ),
        [
            ["backlog-task", "todo", to_do, actor],
            ["completed-task", "cancelled", cancelled, actor],
            ["completed-undated", "cancelled", cancelled, actor],
        ]
        .map(|row| row.map(s).to_vec())
    );
}

#[test]
fn m142_adds_team_ownership_and_confirmation_without_touching_existing_tasks() {
    let conn = at(141);
    insert_task(&conn, "existing-task", "todo", None);

    assert_eq!(migrate(&conn, Some(142)), ran(142, "AgentTaskOwnership"));
    assert_eq!(migrate(&conn, Some(142)), []);

    assert_eq!(
        rows(
            &conn,
            "SELECT task_id, team_id, requires_confirmation, confirmed_at, needs_user
            FROM agent_tasks"
        ),
        [vec![
            s("existing-task"),
            Sql::Null,
            Sql::Integer(0),
            Sql::Null,
            Sql::Integer(0),
        ]]
    );
}

#[test]
fn m143_creates_one_document_table_per_project() {
    let conn = at(142);
    let table = || conn.table_exists(None, "agent_team_workspaces").unwrap();
    assert!(!table());
    assert_eq!(migrate(&conn, Some(143)), ran(143, "TeamWorkspaces"));
    assert_eq!(migrate(&conn, Some(143)), []);
    assert!(table());
}
