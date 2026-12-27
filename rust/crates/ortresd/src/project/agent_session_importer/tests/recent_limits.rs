//! The runtime mode an import runs in, the scanner's budget and the project it refuses.

use ortres_orchestration::dispatch_mode_limit::RuntimeMode;
use ortres_orchestration::event_sink::EventSinkWriteError;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::super::inputs::{AgentSessionRecentThread, SessionWorktree};
use super::super::recent_threads::{decode_imported_transcript_payload, failed_statement};
use super::super::{AgentSessionImportError, AgentSessionImportInput, BoxError};
use super::fakes::FakeScanner;
use super::fixture::*;
use crate::project::project_service::test_fixture::Fixture;

#[tokio::test]
async fn imports_under_a_policy_ceiling_in_the_projects_default_kept_under_the_ceiling() {
    let fixture = Fixture::new();
    fixture.settings.update(json!({
        "defaultRuntimeMode": "full-access",
        "enableAgentHistoryImport": true,
    }));
    let source = candidate(CODEX, "ceiling", "codex");
    let thread_id = import_id(&source);
    let importer = Import::new(
        &fixture,
        Parts {
            ceiling: Some(RuntimeMode::AutoAcceptEdits),
            ..Parts::new(vec![source.importable()])
        },
    );
    assert_eq!(importer.imported().await, counts(1, 0));
    let stored = thread(&fixture, &thread_id).await.unwrap();
    assert_eq!(stored["runtimeMode"], json!("auto-accept-edits"));
    let saved = runtime(&fixture, &thread_id).await.unwrap();
    assert_eq!(saved.runtime_mode, "auto-accept-edits");
}

#[tokio::test]
async fn repeated_imports_reach_linked_worktree_sessions_behind_the_scan_budget() {
    let fixture = Fixture::new();
    let worktree = "/workspace/feature";
    // One more session than the scanner's 100-transcript budget, newest first.
    let sessions: Vec<Candidate> = (0..101)
        .map(|index| {
            let mut session = candidate(CODEX, &format!("session-{index}"), "codex");
            session.worktree = Some(SessionWorktree {
                path: worktree.to_owned(),
                branch: Some("feature".to_owned()),
            });
            session
        })
        .collect();
    let scanner = FakeScanner::new(move |completed| {
        let mut outcomes = Vec::new();
        let (mut read, mut left) = (0, 0);
        for session in &sessions {
            if completed.contains(&session.source) {
                outcomes.push(AgentSessionRecentThread::AlreadyImported {
                    source: session.source.clone(),
                });
            } else if read < 100 {
                read += 1;
                outcomes.push(session.importable());
            } else {
                left += 1;
            }
        }
        if left > 0 {
            outcomes.push(AgentSessionRecentThread::Skipped);
        }
        outcomes
    });
    let importer = Import::new(
        &fixture,
        Parts {
            scanner,
            ..Parts::new(Vec::new())
        },
    );

    assert_eq!(importer.imported().await, counts(100, 1));
    assert_eq!(importer.imported().await, counts(1, 0));
    let oldest = thread(&fixture, "import:codex:session-100").await.unwrap();
    assert_eq!(oldest["worktreePath"], json!(worktree));
}

#[tokio::test]
async fn an_import_refuses_a_missing_project_and_one_that_moved() {
    let fixture = Fixture::new();
    let missing = Import::new(
        &fixture,
        Parts {
            project_root: None,
            ..Parts::new(Vec::new())
        },
    );
    let error = missing.run().await.unwrap_err();
    assert!(
        matches!(&error, AgentSessionImportError::ProjectNotFound { project_id } if project_id == PROJECT_ID),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "Project 'agent-session-import-project' does not exist."
    );

    let importer = Import::of(&fixture, Vec::new());
    let expecting = |root: &str| AgentSessionImportInput {
        project_id: PROJECT_ID.to_owned(),
        expected_workspace_root: Some(root.to_owned()),
    };
    let moved = expecting("/workspace/elsewhere");
    let error = (importer.importer.import_recent_agent_threads(&moved))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, AgentSessionImportError::ProjectChanged { project_id } if project_id == PROJECT_ID),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "Project 'agent-session-import-project' changed directories. Scan for projects again before importing history."
    );
    let same = expecting("/workspace/project/");
    let accepted = (importer.importer.import_recent_agent_threads(&same))
        .await
        .unwrap();
    assert_eq!(accepted, counts(0, 0));
}

#[tokio::test]
async fn skips_a_claude_session_that_cannot_be_resumed_and_a_thread_of_another_project() {
    let fixture = Fixture::new();
    let unresumable = [
        "agent-1",
        "020e7f00-dce6-906b-8ec6-ed90498945d6",
        "020e7f00-dce6-406b-cec6-ed90498945d6",
        "020e7f00-dce6-406b-8ec6-ed90498945d",
    ]
    .map(|session_id| candidate(CLAUDE, session_id, "claudeAgent"));
    let importer = Import::of(
        &fixture,
        unresumable.each_ref().map(Candidate::importable).to_vec(),
    );
    assert_eq!(importer.imported().await, counts(0, 4));
    assert_eq!(importer.published(), Vec::<serde_json::Value>::new());

    let source = candidate(CODEX, "elsewhere", "codex");
    let importer = Import::of(&fixture, vec![source.importable()]);
    assert_eq!(importer.imported().await, counts(1, 0));
    let other = AgentSessionImportInput {
        project_id: "another-project".to_owned(),
        expected_workspace_root: None,
    };
    let result = importer.importer.import_recent_agent_threads(&other).await;
    assert_eq!(result.unwrap(), counts(0, 1));
}

#[test]
fn a_payload_with_one_source_that_does_not_decode_holds_none() {
    let source = json!(candidate(CODEX, "stored", "codex").source);
    let decoded = |payload| decode_imported_transcript_payload(&payload).map(|found| found.len());
    assert_eq!(
        decoded(json!({ "cwd": "/a", "importedTranscripts": [source] })),
        Some(1)
    );
    assert_eq!(decoded(json!({ "cwd": "/a" })), Some(0));
    assert_eq!(decoded(json!(null)), None);
    assert_eq!(
        decoded(json!({ "cwd": 1, "importedTranscripts": [source] })),
        None
    );
    for (key, value) in [
        ("provider", json!("cursor")),
        ("providerInstanceId", json!("1codex")),
        ("filePath", json!("  ")),
        ("size", json!(-1)),
        ("inode", json!(true)),
    ] {
        let mut broken = source.clone();
        broken[key] = value;
        assert_eq!(
            decoded(json!({ "importedTranscripts": [source, broken] })),
            None,
            "{key}"
        );
    }
    let mut missing = source.clone();
    missing.as_object_mut().unwrap().remove("mtimeMs");
    assert_eq!(decoded(json!({ "importedTranscripts": [missing] })), None);
}

#[test]
fn the_log_names_what_sqlite_said_and_quotes_no_message() {
    let logged = |cause| {
        failed_statement(&BoxError::from(EventSinkWriteError {
            event_count: 6,
            command_id: None,
            cause: Some(cause),
        }))
    };
    assert_eq!(
        logged(json!({ "message": "locked", "errcode": 5, "errstr": "database is locked" })),
        Some("SQLITE(5) database is locked".to_owned())
    );
    let quoting = json!({ "message": "invalid type: string \"Fix the login\"" });
    assert_eq!(logged(quoting), None);
    assert_eq!(failed_statement(&"no write".into()), None);
}
