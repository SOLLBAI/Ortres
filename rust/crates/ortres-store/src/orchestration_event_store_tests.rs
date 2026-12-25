//! `apps/server/src/persistence/OrchestrationEventStore{,.sequence}.test.ts`: the reads.

#![allow(clippy::unwrap_used, clippy::panic)]

use pretty_assertions::assert_eq;

use super::*;
use crate::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};

fn database() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    let options = RunMigrationsOptions {
        to_migration_inclusive: None,
    };
    run_migrations(&connection, options, &run_migration_module, &mut |_| {}).unwrap();
    connection
}

struct Seed<'a> {
    kind: &'a str,
    stream: &'a str,
    event_type: &'a str,
    command: Option<&'a str>,
    payload: &'a str,
    version: i64,
}

const SEED: Seed<'static> = Seed {
    kind: "thread",
    stream: "thread:1",
    event_type: "provider-session.detached",
    command: None,
    payload: r#"{"providerSessionId":"session:1","detachedAt":"2026-09-03T00:00:00.000Z"}"#,
    version: 2,
};

const PROJECT_PAYLOAD: &str = r#"{"projectId":"project:1","title":"Sequence fixture","workspaceRoot":"/tmp/sequence-fixture","defaultModelSelection":null,"scripts":[],"createdAt":"2026-09-03T00:00:00.000Z","updatedAt":"2026-09-03T00:00:00.000Z"}"#;

fn insert(connection: &Connection, seed: &Seed<'_>) -> i64 {
    connection
        .prepare_cached(
            "INSERT INTO orchestration_events (
               event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at,
               command_id, actor_kind, payload_json, metadata_json, application_event_version
             )
             SELECT 'event:' || n, ?1, ?2, n, ?3, '2026-09-03T00:00:00.000Z', ?4, 'server', ?5,
               '{}', ?6
             FROM (SELECT COALESCE(MAX(sequence), 0) + 1 AS n FROM orchestration_events)
             RETURNING sequence",
        )
        .unwrap()
        .query_row(
            params![
                seed.kind,
                seed.stream,
                seed.event_type,
                seed.command,
                seed.payload,
                seed.version
            ],
            |row| row.get(0),
        )
        .unwrap()
}

fn sequences(events: &[Value]) -> Vec<i64> {
    events
        .iter()
        .map(|event| event["sequence"].as_i64().unwrap())
        .collect()
}

/// Every page of `readApplicationEvents`.
fn replay(connection: &Connection, after: i64, through: i64, skip: bool) -> Stored<Vec<Value>> {
    let mut events = Vec::new();
    let mut cursor = Some(after);
    while let Some(after) = cursor {
        let page = read_application_events_page(connection, after, through, skip)?;
        events.extend(page.events);
        cursor = page.next;
    }
    Ok(events)
}

// OrchestrationEventStore.sequence.test.ts:72
#[test]
fn keeps_application_and_scoped_agent_high_water_marks_separate_from_legacy_history() {
    let connection = database();
    let application = || latest_application_sequence(&connection).unwrap();
    let agent = |thread: Option<&str>| latest_agent_sequence(&connection, thread).unwrap();
    let thread = |stream: &'static str, version| Seed {
        stream,
        version,
        ..SEED
    };
    let project = |version| Seed {
        kind: "project",
        stream: "project:1",
        event_type: "project.created",
        payload: PROJECT_PAYLOAD,
        version,
        ..SEED
    };
    assert_eq!(
        (application(), agent(None), agent(Some("target"))),
        (0, 0, 0)
    );

    insert(&connection, &thread("legacy-only", 1));
    assert_eq!((application(), agent(Some("legacy-only"))), (0, 0));

    let legacy_project = insert(&connection, &project(1));
    let target = insert(&connection, &thread("target", 2));
    let other = insert(&connection, &thread("other", 2));
    assert_eq!(
        (application(), agent(None), agent(Some("target"))),
        (other, other, target)
    );

    let project_event = insert(&connection, &project(2));
    insert(&connection, &thread("target", 1));
    insert(&connection, &thread("target", 3));
    assert_eq!(
        (application(), agent(None), agent(Some("target"))),
        (project_event, other, target)
    );
    assert_eq!(agent(Some("missing")), 0);

    connection
        .execute(
            "DELETE FROM orchestration_events WHERE sequence > ?1",
            [legacy_project],
        )
        .unwrap();
    assert_eq!(
        (application(), agent(None), agent(Some("target"))),
        (legacy_project, 0, 0)
    );
}

// OrchestrationEventStore.sequence.test.ts:115, without its live stream
#[test]
fn preserves_mixed_application_paging_and_scoped_replay() {
    let connection = database();
    let rows: Vec<(usize, i64)> = (0..1_560)
        .map(|index| {
            let command = Some(if index % 5 == 0 {
                "selected-command"
            } else {
                "other-command"
            });
            let version = if index % 3 == 0 { 1 } else { 2 };
            let seed = if index % 3 == 1 {
                Seed {
                    kind: "project",
                    stream: "project:1",
                    event_type: "project.created",
                    payload: PROJECT_PAYLOAD,
                    command,
                    version,
                }
            } else {
                Seed {
                    stream: if index % 2 == 0 { "target" } else { "other" },
                    command,
                    version,
                    ..SEED
                }
            };
            (index, insert(&connection, &seed))
        })
        .collect();
    let (after, through) = (rows[25].1, rows[1_525].1);
    let in_range = |wanted: fn(usize) -> bool| -> Vec<i64> {
        rows.iter()
            .filter(|(index, sequence)| wanted(*index) && *sequence > after && *sequence <= through)
            .map(|(_, sequence)| *sequence)
            .collect()
    };
    let events = replay(&connection, after, through, false).unwrap();
    assert_eq!(sequences(&events), in_range(|index| index % 3 != 0));
    let first = read_application_events_page(&connection, after, through, false).unwrap();
    assert_eq!(first.events.len(), 500);
    assert_eq!(first.next, sequences(&first.events).last().copied());

    let filter = AgentEventFilter {
        through_sequence: Some(through),
        thread_id: Some("target".to_owned()),
        command_id: Some("selected-command".to_owned()),
        event_type: None,
    };
    let scoped = read_agent_events_page(&connection, after, 17, &filter).unwrap();
    let mut wanted = in_range(|index| index % 3 == 2 && index % 2 == 0 && index % 5 == 0);
    wanted.truncate(17);
    assert_eq!(sequences(&scoped.events), wanted);
}

// OrchestrationEventStore.test.ts:296, without its live stream
#[test]
fn orders_project_and_v2_agent_events_in_the_retained_application_event_source() {
    let connection = database();
    let now = "2026-01-02T00:00:00.000Z";
    let baseline = latest_application_sequence(&connection).unwrap();
    let project_event = append_project_event(
        &connection,
        &json!({
            "type": "project.created",
            "eventId": "event-project-shared-stream",
            "aggregateKind": "project",
            "aggregateId": "project-shared-stream",
            "occurredAt": now,
            "commandId": "command-project-shared-stream",
            "causationEventId": null,
            "correlationId": "command-project-shared-stream",
            "metadata": {},
            "payload": {
                "projectId": "project-shared-stream",
                "title": "Shared stream",
                "workspaceRoot": "/tmp/shared-stream",
                "defaultModelSelection": null,
                "scripts": [],
                "createdAt": now,
                "updatedAt": now,
            },
        }),
    )
    .unwrap();
    let thread_events = OrchestrationEventLog::default()
        .append_agent_events(
            &connection,
            Some("command-thread-shared-stream"),
            &[json!({
                "id": "event-thread-shared-stream",
                "type": "thread.created",
                "threadId": "thread-shared-stream",
                "providerInstanceId": "codex",
                "occurredAt": now,
                "payload": {
                    "id": "thread-shared-stream",
                    "projectId": "project-shared-stream",
                    "title": "Thread",
                    "providerInstanceId": "codex",
                    "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
                    "runtimeMode": "full-access",
                    "interactionMode": "default",
                    "branch": null,
                    "worktreePath": null,
                    "activeProviderThreadId": null,
                    "lineage": {
                        "rootThreadId": "thread-shared-stream",
                        "parentThreadId": null,
                        "relationshipToParent": null,
                    },
                    "forkedFrom": null,
                    "createdBy": "user",
                    "creationSource": "web",
                    "createdAt": now,
                    "updatedAt": now,
                    "archivedAt": null,
                    "settledOverride": null,
                    "settledAt": null,
                    "lastVisitedAt": null,
                    "deletedAt": null,
                },
            })],
        )
        .unwrap();
    let through = latest_application_sequence(&connection).unwrap();
    let events = replay(&connection, baseline, through, false).unwrap();
    assert_eq!(events, [project_event, thread_events[0].clone()]);
    assert!(events[0].get("aggregateKind").is_some());
    assert!(events[1].get("event").is_some());
}

// OrchestrationEventStore.test.ts:395
#[test]
fn measures_only_a_bounded_thread_replay_before_decoding_its_payloads() {
    let connection = database();
    let unicode = r#"{"text":"🦊"}"#;
    let oversized = format!("{{{}", "x".repeat(1_048_576));
    let bytes = |text: &str| i64::try_from(text.len()).unwrap();
    let event = |stream, payload, event_type, version| {
        insert(
            &connection,
            &Seed {
                stream,
                payload,
                event_type,
                version,
                ..SEED
            },
        )
    };
    let updated = "thread.metadata-updated";
    let first = event("measured", unicode, "thread.created", 2);
    event("unrelated", &oversized, updated, 2);
    event("measured", &oversized, updated, 1);
    let head = event("measured", &oversized, updated, 2);
    let later = event("measured", "{}", updated, 2);
    let stats = |after, through, max_events| {
        agent_replay_stats(&connection, "measured", after, through, max_events).unwrap()
    };
    assert_eq!(
        stats(0, head, 128),
        AgentReplayStats {
            event_count: 2,
            raw_payload_bytes: bytes(unicode) + bytes(&oversized),
            has_create_event: true,
        }
    );
    assert_eq!(
        stats(first, head, 128),
        AgentReplayStats {
            event_count: 1,
            raw_payload_bytes: bytes(&oversized),
            has_create_event: false,
        }
    );
    assert_eq!(stats(0, later, 1).event_count, 2);
    assert_eq!(
        stats(later, head, 128),
        AgentReplayStats {
            event_count: 0,
            raw_payload_bytes: 0,
            has_create_event: false,
        }
    );
    assert_eq!(
        replay_stats(&connection, 0, head).unwrap(),
        ReplayStats {
            event_count: 3,
            raw_payload_bytes: bytes(unicode) + 2 * bytes(&oversized),
        }
    );
}

// OrchestrationEventStore.test.ts:468, its three cases
#[test]
fn replay_skips_unknown_types_but_rejects_malformed_known_payloads() {
    for (reader, kind) in [
        ("agent", "thread"),
        ("application", "thread"),
        ("application", "project"),
    ] {
        let connection = database();
        let event = |event_type, payload| {
            insert(
                &connection,
                &Seed {
                    kind,
                    event_type,
                    payload,
                    ..SEED
                },
            )
        };
        let filter = |through| AgentEventFilter {
            through_sequence: Some(through),
            thread_id: Some(SEED.stream.to_owned()),
            ..AgentEventFilter::default()
        };
        let read = |after, through, skip, limit: i64| -> Stored<Vec<i64>> {
            if reader == "application" {
                return replay(&connection, after, through, skip).map(|events| sequences(&events));
            }
            let mut read = Vec::new();
            let mut page = Some((after, limit));
            while let Some((after, remaining)) = page {
                let filter = filter(through);
                let (events, rows, next) = if skip {
                    let page =
                        read_known_agent_events_page(&connection, after, remaining, &filter)?;
                    let rows = page.events.len() + page.skipped.len();
                    (page.events, rows, page.next)
                } else {
                    let page = read_agent_events_page(&connection, after, remaining, &filter)?;
                    let rows = page.events.len();
                    (page.events, rows, page.next)
                };
                read.extend(sequences(&events));
                page = next.map(|next| (next, remaining - i64::try_from(rows).unwrap()));
            }
            Ok(read)
        };
        let (known, payload, foreign) = if kind == "thread" {
            (SEED.event_type, SEED.payload, "project.meta-updated")
        } else {
            (
                "project.meta-updated",
                r#"{"projectId":"project:1","updatedAt":"2026-01-05T00:00:00.000Z"}"#,
                SEED.event_type,
            )
        };
        let before = event(known, payload);
        for _ in 0..1_000 {
            event("future.event", "not JSON");
        }
        event(foreign, "{}");
        let after = event(known, payload);
        let high_water = event("future.trailing", "{}");
        event(known, payload);
        let case = format!("{reader} {kind}");
        assert_eq!(
            read(0, high_water, true, i64::MAX).unwrap(),
            [before, after],
            "{case}"
        );
        let refused = |result: Stored<Vec<i64>>| {
            matches!(result, Err(OrchestrationEventStoreError::Decode(_)))
        };
        assert!(refused(read(0, high_water, false, i64::MAX)), "{case}");
        if reader == "agent" {
            assert_eq!(read(0, high_water, true, 2).unwrap(), [before]);
        }
        let before_broken = latest_application_sequence(&connection).unwrap();
        let broken = event(
            if kind == "thread" {
                "thread.metadata-updated"
            } else {
                "project.created"
            },
            "{}",
        );
        assert!(
            refused(read(before_broken, broken, true, i64::MAX)),
            "{case}"
        );
    }
}

#[test]
fn a_full_page_of_unknown_types_leads_to_the_known_event_after_it() {
    let connection = database();
    let unknown = Seed {
        event_type: "future.🚀",
        payload: "{}",
        ..SEED
    };
    let last_unknown = (0..READ_PAGE_SIZE)
        .map(|_| insert(&connection, &unknown))
        .max()
        .unwrap();
    let known = insert(&connection, &SEED);

    let page = read_application_events_page(&connection, 0, known, true).unwrap();
    assert_eq!(page.events, Vec::<Value>::new());
    assert_eq!(page.next, Some(last_unknown));
    assert_eq!(page.skipped.len(), 500);
    assert_eq!(
        page.skipped.last(),
        Some(&SkippedEvent {
            aggregate_kind: "thread".to_owned(),
            sequence: last_unknown,
            event_type_length: 9,
        })
    );
    let page = read_application_events_page(&connection, last_unknown, known, true).unwrap();
    assert_eq!(sequences(&page.events), [known]);
    assert_eq!((page.skipped, page.next), (Vec::new(), None));
}
