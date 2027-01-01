use std::collections::BTreeSet;
use std::sync::Arc;

use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_store::control_reads::ControlReadError;
use ortres_store::provider_session_runtime::{
    self, AgentSessionImportSource, ProviderSessionRuntime, RecordImportedTranscriptInput,
};
use ortres_store::thread_records::ProjectionRecordField;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::AgentSessionImportError;
use super::super::inputs::{AgentSessionRecentThread, HistoryRole, ScanOperation, SessionWorktree};
use super::super::recent_threads::decode_imported_transcript_payload;
use super::fakes::{FakeScanner, Gate};
use super::fixture::*;
use crate::project::project_service::test_fixture::Fixture;

fn published_threads(import: &Import) -> BTreeSet<String> {
    (import.published().iter())
        .map(|stored| stored["event"]["threadId"].as_str().unwrap().to_owned())
        .collect()
}

fn imported_transcripts(runtime: &ProviderSessionRuntime) -> Vec<AgentSessionImportSource> {
    decode_imported_transcript_payload(runtime.runtime_payload.as_ref().unwrap()).unwrap()
}

#[tokio::test]
async fn ignores_owned_sessions_including_archived_threads_but_imports_deleted_owners_other_instances_and_unowned_sessions()
 {
    let fixture = Fixture::new();
    let active = candidate(CODEX, "active", "codex");
    let archived = candidate(
        CLAUDE,
        "020e7f00-dce6-406b-8ec6-ed90498945d6",
        "claudeAgent",
    );
    let deleted = candidate(CODEX, "deleted", "codex");
    let owned_pi = candidate(PI, "owned-pi", "pi");
    let owners = [
        seed_owner(&fixture, &active, Lifecycle::Active).await,
        seed_owner(&fixture, &archived, Lifecycle::Archived).await,
        seed_owner(&fixture, &deleted, Lifecycle::Deleted).await,
        seed_owner(&fixture, &owned_pi, Lifecycle::Active).await,
    ];
    let mut before = Vec::new();
    for owner in &owners {
        let fields = [ProjectionRecordField::ProviderThreads];
        before.push(records(&fixture, owner, &fields).await);
    }
    let other_instance = candidate(
        ("claude-other", CLAUDE.1),
        &archived.source.provider_session_id,
        "claudeAgent",
    );
    let mut unowned = candidate(CODEX, "unowned", "codex");
    unowned.thread.omitted_message_count = 1;
    unowned.worktree = Some(SessionWorktree {
        path: "/workspace/project/.claude/worktrees/feat".to_owned(),
        branch: Some("feat".to_owned()),
    });
    let unowned_pi = candidate(PI, "unowned-pi", "pi");
    let importer = Import::of(
        &fixture,
        [
            &active,
            &archived,
            &deleted,
            &owned_pi,
            &other_instance,
            &unowned,
            &unowned_pi,
        ]
        .map(Candidate::importable)
        .to_vec(),
    );

    assert_eq!(importer.imported().await, counts(4, 0));
    for source in [&active, &archived, &owned_pi] {
        let thread_id = import_id(source);
        assert_no_thread(&fixture, &thread_id).await;
        assert_eq!(events(&fixture, &thread_id).await, Vec::<Vec<Value>>::new());
        assert_eq!(runtime(&fixture, &thread_id).await, None);
    }
    let mut after = Vec::new();
    for owner in &owners {
        let fields = [ProjectionRecordField::ProviderThreads];
        after.push(records(&fixture, owner, &fields).await);
    }
    assert_eq!(after, before);
    assert_eq!(
        published_threads(&importer),
        BTreeSet::from([
            import_id(&deleted),
            import_id(&other_instance),
            import_id(&unowned),
            import_id(&unowned_pi),
        ])
    );
    for source in [&deleted, &other_instance, &unowned, &unowned_pi] {
        let thread_id = import_id(source);
        let stored = records(
            &fixture,
            &thread_id,
            &[
                ProjectionRecordField::Messages,
                ProjectionRecordField::TurnItems,
                ProjectionRecordField::ProviderThreads,
            ],
        )
        .await;
        assert_eq!(
            message_texts(&fixture, &thread_id).await,
            ["Fix it", "Fixed"]
        );
        let notices: Vec<&Value> = (stored.turn_items.iter())
            .filter(|item| item["type"] == "system_notice")
            .collect();
        if source.source == unowned.source {
            assert_eq!(notices.len(), 1);
            assert_eq!(&stored.turn_items[0], notices[0]);
            assert_eq!(notices[0]["ordinal"], json!(1));
            assert_eq!(notices[0]["runId"], Value::Null);
            let notice = notices[0]["message"].as_str().unwrap();
            assert!(
                notice.contains("1 earlier message was not imported"),
                "{notice}"
            );
        } else {
            assert_eq!(notices, Vec::<&Value>::new());
        }
        let worktree = source.worktree.as_ref();
        assert_eq!(stored.thread["historyOrigin"], json!("v1_import"));
        assert_eq!(
            stored.thread["worktreePath"],
            json!(worktree.map(|worktree| &worktree.path))
        );
        assert_eq!(
            stored.thread["branch"],
            json!(worktree.and_then(|worktree| worktree.branch.as_ref()))
        );
        assert_eq!(
            stored.thread["activeProviderThreadId"],
            stored.provider_threads[0]["id"]
        );
        assert_eq!(
            stored.provider_threads[0]["nativeThreadRef"]["nativeId"],
            json!(native_id(source))
        );
        let saved = runtime(&fixture, &thread_id).await.unwrap();
        assert_eq!(
            saved.provider_instance_id.as_ref(),
            Some(&source.source.provider_instance_id)
        );
        let cursor = if source.source.provider == "claudeAgent" {
            json!({ "threadId": thread_id, "resume": source.source.provider_session_id })
        } else {
            json!({ "threadId": native_id(source) })
        };
        assert_eq!(saved.resume_cursor, Some(cursor));
        assert_eq!(
            saved.runtime_payload.as_ref().unwrap()["cwd"],
            json!(worktree.map_or(ROOT, |worktree| &worktree.path))
        );
        assert_eq!(
            imported_transcripts(&saved),
            std::slice::from_ref(&source.source)
        );
    }
}

#[tokio::test]
async fn brings_back_a_deleted_import_with_its_continued_transcript() {
    let fixture = Fixture::new();
    let first = candidate(CODEX, "deleted-reimport", "codex");
    let thread_id = import_id(&first);
    let initial = Import::of(&fixture, vec![first.importable()]);
    assert_eq!(initial.imported().await, counts(1, 0));

    let mut deleted = thread(&fixture, &thread_id).await.unwrap();
    deleted["deletedAt"] = json!(TIMESTAMP);
    deleted["updatedAt"] = json!(TIMESTAMP);
    write(
        &fixture,
        vec![event(&thread_id, "deleted", "thread.deleted", deleted)],
    )
    .await;

    let continued = continued(&first, ["Continue outside", "Continued outside"]);
    let scanner = FakeScanner::new(move |completed| {
        assert!(completed.is_empty(), "{completed:?}");
        vec![continued.importable()]
    });
    let importer = Import::new(
        &fixture,
        Parts {
            scanner,
            ..Parts::new(Vec::new())
        },
    );

    assert_eq!(importer.imported().await, counts(1, 0));
    let restored = records(
        &fixture,
        &thread_id,
        &[
            ProjectionRecordField::Messages,
            ProjectionRecordField::ProviderThreads,
        ],
    )
    .await;
    assert!(restored.thread["deletedAt"].is_null());
    assert_eq!(restored.thread["title"], json!("Imported thread"));
    assert_eq!(
        message_texts(&fixture, &thread_id).await,
        ["Fix it", "Fixed", "Continue outside", "Continued outside"]
    );
    let saved = runtime(&fixture, &thread_id).await.unwrap();
    assert!(
        imported_transcripts(&saved)
            .iter()
            .any(|source| source.size == 200)
    );
}

#[tokio::test]
async fn tolerates_a_missing_transcript_owner_but_propagates_failed_ownership_reads() {
    let fixture = Fixture::new();
    let source = candidate(CODEX, "ownership-read", "codex");
    let thread_id = import_id(&source);
    let missing = ProviderSessionRuntime {
        thread_id: "missing-owner".to_owned(),
        provider_name: "codex".to_owned(),
        provider_instance_id: Some(source.source.provider_instance_id.clone()),
        adapter_key: "codex".to_owned(),
        runtime_mode: "full-access".to_owned(),
        status: "stopped".to_owned(),
        last_seen_at: TIMESTAMP.to_owned(),
        resume_cursor: None,
        runtime_payload: Some(json!({ "importedTranscripts": [&source.source] })),
    };
    fixture
        .deps
        .sql
        .run(|connection| {
            let repository = provider_session_runtime::make(connection);
            repository.upsert(&missing, Default::default()).unwrap();
            repository
                .record_imported_transcript(&RecordImportedTranscriptInput {
                    thread_id: "missing-owner".to_owned(),
                    source: source.source.clone(),
                })
                .unwrap();
        })
        .await;
    let importer = Import::of(&fixture, vec![source.importable()]);
    assert_eq!(importer.imported().await, counts(1, 0));

    fixture
        .execute(&format!(
            "UPDATE orchestration_v2_projection_threads SET payload_json = '{{}}'
             WHERE thread_id = '{thread_id}'"
        ))
        .await;
    let error = importer.run().await.unwrap_err();
    let AgentSessionImportError::Scan(scan) = error else {
        panic!("{error:?}")
    };
    assert_eq!(scan.operation, ScanOperation::ReadProjects);
    let cause = scan.cause.downcast_ref::<OrchestratorError>();
    let Some(OrchestratorError::Projection {
        thread_id: failed,
        cause: Some(cause),
    }) = cause
    else {
        panic!("{:?}", scan.cause)
    };
    assert_eq!(failed, &thread_id);
    assert!(
        matches!(
            cause.downcast_ref::<ControlReadError>(),
            Some(ControlReadError::Read(_))
        ),
        "{cause:?}"
    );
}

#[tokio::test]
async fn rechecks_ownership_after_the_import_reaches_the_commit_transaction() {
    let fixture = Fixture::new();
    let source = candidate(CODEX, "claimed-during-import", "codex");
    let gate = Gate::new();
    let importer = Arc::new(Import::new(
        &fixture,
        Parts {
            gate: Some(Arc::clone(&gate)),
            ..Parts::new(vec![source.importable()])
        },
    ));
    let pending = tokio::spawn({
        let importer = Arc::clone(&importer);
        async move { importer.imported().await }
    });
    gate.entered.notified().await;
    // Commit ownership after all pre-transaction reads, before the import acquires SQLite.
    let owner = seed_owner(&fixture, &source, Lifecycle::Active).await;
    gate.open();
    assert_eq!(pending.await.unwrap(), counts(0, 0));
    assert_eq!(importer.imported().await, counts(0, 0));
    assert_no_thread(&fixture, &import_id(&source)).await;
    assert_eq!(
        events(&fixture, &import_id(&source)).await,
        Vec::<Vec<Value>>::new()
    );
    assert_eq!(runtimes(&fixture).await, []);
    assert_eq!(importer.published(), Vec::<Value>::new());
    let fields = [ProjectionRecordField::ProviderThreads];
    let owned = records(&fixture, &owner, &fields).await;
    assert_eq!(owned.provider_threads[0]["appThreadId"], json!(owner));
}

const FAIL_RUNTIME: &str = "CREATE TEMP TRIGGER fail_runtime BEFORE INSERT ON
     provider_session_runtime BEGIN SELECT RAISE(ABORT, 'test runtime failure'); END";

#[tokio::test]
async fn retries_failed_commits_and_runtime_persistence_without_replaying_committed_history() {
    let fixture = Fixture::new();
    let source = candidate(CODEX, "retry", "codex");
    let thread_id = import_id(&source);
    let importer = Import::of(&fixture, vec![source.importable()]);
    fixture
        .execute(
            "CREATE TEMP TRIGGER fail_import BEFORE INSERT ON orchestration_events
             WHEN NEW.event_type = 'message.updated'
             BEGIN SELECT RAISE(ABORT, 'test publication failure'); END",
        )
        .await;
    assert_eq!(importer.imported().await, counts(0, 1));
    assert_eq!(events(&fixture, &thread_id).await, Vec::<Vec<Value>>::new());
    assert_no_thread(&fixture, &thread_id).await;
    assert_eq!(runtimes(&fixture).await, []);
    assert_eq!(importer.published(), Vec::<Value>::new());
    fixture.execute("DROP TRIGGER fail_import").await;

    fixture.execute(FAIL_RUNTIME).await;
    assert_eq!(importer.imported().await, counts(0, 1));
    let committed = events(&fixture, &thread_id).await;
    assert_eq!(committed.len(), 6);
    assert_eq!(importer.published().len(), 6);
    assert_eq!(runtimes(&fixture).await, []);
    fixture.execute("DROP TRIGGER fail_runtime").await;

    assert_eq!(importer.imported().await, counts(0, 0));
    assert_eq!(importer.imported().await, counts(0, 0));
    assert_eq!(events(&fixture, &thread_id).await, committed);
    assert_eq!(importer.published().len(), 6);
    assert_eq!(
        message_texts(&fixture, &thread_id).await,
        ["Fix it", "Fixed"]
    );
    let saved = runtime(&fixture, &thread_id).await.unwrap();
    assert_eq!(
        saved.provider_instance_id.as_ref(),
        Some(&source.source.provider_instance_id)
    );
    assert_eq!(
        saved.resume_cursor,
        Some(json!({ "threadId": source.source.provider_session_id }))
    );
    assert_eq!(
        imported_transcripts(&saved),
        std::slice::from_ref(&source.source)
    );
}

#[tokio::test]
async fn counts_only_new_threads_when_re_importing_cached_and_recovered_transcripts() {
    let fixture = Fixture::new();
    let cached = candidate(
        CLAUDE,
        "020e7f00-dce6-406b-8ec6-ed90498945d6",
        "claudeAgent",
    );
    let mut recovered = candidate(CODEX, "recovered", "codex");
    let initial = Import::of(&fixture, vec![cached.importable(), recovered.importable()]);
    assert_eq!(initial.imported().await, counts(2, 0));
    let before = events(&fixture, &import_id(&recovered)).await;
    // The file changed on disk but still holds the imported messages.
    recovered.source.size += 100;
    recovered.source.mtime_ms = Some(3.0);
    let duplicate = AgentSessionImportSource {
        file_path: "/tmp/duplicate.jsonl".to_owned(),
        ..recovered.source.clone()
    };
    let fresh = candidate(CODEX, "fresh", "codex");
    let repeated = Import::of(
        &fixture,
        vec![
            AgentSessionRecentThread::AlreadyImported {
                source: cached.source.clone(),
            },
            recovered.importable(),
            AgentSessionRecentThread::Duplicate {
                source: duplicate.clone(),
            },
            fresh.importable(),
            AgentSessionRecentThread::Skipped,
        ],
    );

    assert_eq!(repeated.imported().await, counts(1, 1));
    assert_eq!(events(&fixture, &import_id(&recovered)).await, before);
    assert_eq!(
        published_threads(&repeated),
        BTreeSet::from([import_id(&fresh)])
    );
    let saved = runtime(&fixture, &import_id(&recovered)).await.unwrap();
    assert_eq!(
        imported_transcripts(&saved),
        [recovered.source.clone(), duplicate]
    );
}

/// The same session after it was used outside the app.
fn continued(first: &Candidate, texts: [&str; 2]) -> Candidate {
    let mut continued = first.clone();
    continued.source.size = 200;
    continued.source.mtime_ms = Some(3.0);
    continued.thread.messages.extend([
        message(HistoryRole::User, texts[0]),
        message(HistoryRole::Assistant, texts[1]),
    ]);
    continued
}

#[tokio::test]
async fn does_not_certify_new_native_history_after_a_partial_import_retry() {
    let fixture = Fixture::new();
    let original = candidate(CODEX, "partial-retry", "codex");
    let thread_id = import_id(&original);
    let importer = Import::of(&fixture, vec![original.importable()]);
    fixture.execute(FAIL_RUNTIME).await;
    assert_eq!(importer.imported().await, counts(0, 1));
    fixture.execute("DROP TRIGGER fail_runtime").await;
    assert_eq!(runtimes(&fixture).await, []);
    let continued = continued(&original, ["Continue outside T3", "Native continuation"]);
    // The thread holds only the original messages, so the continued transcript stays unrecorded.
    let again = Import::of(&fixture, vec![continued.importable()]);
    assert_eq!(again.imported().await, counts(0, 1));
    assert_eq!(runtimes(&fixture).await, []);
    assert_eq!(
        message_texts(&fixture, &thread_id).await,
        ["Fix it", "Fixed"]
    );
}

#[tokio::test]
async fn does_not_record_a_changed_transcript_as_imported_without_its_new_messages() {
    let fixture = Fixture::new();
    let first = candidate(
        CLAUDE,
        "6f1c2a7e-3b4d-4e5f-9a8b-1c2d3e4f5a6b",
        "claudeAgent",
    );
    let thread_id = import_id(&first);
    let importer = Import::of(&fixture, vec![first.importable()]);
    assert_eq!(importer.imported().await, counts(1, 0));

    let continued = continued(&first, ["Continue", "Continued"]);
    Import::of(&fixture, vec![continued.importable()])
        .imported()
        .await;

    let recorded = imported_transcripts(&runtime(&fixture, &thread_id).await.unwrap());
    let texts = message_texts(&fixture, &thread_id).await;
    let records_changed_transcript = recorded.iter().any(|source| source.size == 200);
    let shows_new_messages = texts.iter().any(|text| text == "Continued");
    assert!(
        !(records_changed_transcript && !shows_new_messages),
        "{recorded:?} {texts:?}"
    );
}

#[tokio::test]
async fn does_not_record_a_transcript_rewritten_at_the_same_length() {
    let fixture = Fixture::new();
    let first = candidate(CODEX, "rewritten", "codex");
    let importer = Import::of(&fixture, vec![first.importable()]);
    assert_eq!(importer.imported().await, counts(1, 0));
    let mut rewritten = first.clone();
    rewritten.source.size = 200;
    rewritten.thread.messages[1].text = "Fixed differently".to_owned();
    let again = Import::of(&fixture, vec![rewritten.importable()]);
    assert_eq!(again.imported().await, counts(0, 1));
    let saved = runtime(&fixture, &import_id(&first)).await.unwrap();
    assert_eq!(
        imported_transcripts(&saved),
        std::slice::from_ref(&first.source)
    );
}
