//! Missing #1485 `agentSessions.import` cases from `AgentSessionScanner.test.ts`.

use std::fs::{self, File};
use std::io::Write as _;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use ortres_store::payload_scalars::iso_millis;
use ortres_store::provider_session_runtime::AgentSessionImportSource;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::{Host, host, recent, write_file};
use crate::project::agent_session_importer::inputs::AgentSessionRecentThread;
use crate::project::agent_session_scanner::records::opened;
use crate::workspace_paths::{path_join, path_resolve};

const NOW_MS: i64 = 1_787_572_800_000;

fn millis(iso: &str) -> i64 {
    iso_millis(iso).unwrap()
}

fn minimal_cases() -> Value {
    json!({
        "files": [{ "path": "home/.codex/.keep", "text": "", "mtimeMs": 0 }],
        "codexState": [],
        "projects": [],
        "providerInstances": {
            "claudeAgent": {
                "driver": "claudeAgent",
                "enabled": true,
                "config": { "homePath": "~/.claude" },
            },
            "codex": {
                "driver": "codex",
                "enabled": true,
                "config": { "homePath": "~/.codex" },
            },
            "pi": {
                "driver": "pi",
                "enabled": true,
                "environment": [
                    {
                        "name": "PI_CODING_AGENT_DIR",
                        "value": "~/.claude/pi-agent",
                        "sensitive": false,
                    },
                    {
                        "name": "PI_CODING_AGENT_SESSION_DIR",
                        "value": "",
                        "sensitive": false,
                    },
                ],
                "config": {},
            },
        },
        "nowMs": NOW_MS,
    })
}

async fn empty_host() -> Host {
    host(&minimal_cases()).await
}

fn at(host: &Host, relative: &str) -> String {
    path_resolve(&[&path_join(&host.root, relative)])
}

fn workspace(host: &Host, name: &str) -> String {
    let path = at(host, &format!("workspaces/{name}"));
    fs::create_dir_all(&path).unwrap();
    path
}

fn transcript_path(host: &Host, relative: &str) -> String {
    at(host, &format!("home/{relative}"))
}

fn base_provider_instances(host: &Host) -> serde_json::Map<String, Value> {
    let claude = at(host, "home/.claude");
    let codex = at(host, "home/.codex");
    let pi_agent = path_join(&claude, "pi-agent");
    let mut instances = serde_json::Map::new();
    instances.insert(
        "claudeAgent".to_owned(),
        json!({
            "driver": "claudeAgent",
            "enabled": true,
            "config": { "homePath": claude },
        }),
    );
    instances.insert(
        "codex".to_owned(),
        json!({
            "driver": "codex",
            "enabled": true,
            "config": { "homePath": codex },
        }),
    );
    instances.insert(
        "pi".to_owned(),
        json!({
            "driver": "pi",
            "enabled": true,
            "environment": [
                {
                    "name": "PI_CODING_AGENT_DIR",
                    "value": pi_agent,
                    "sensitive": false,
                },
                {
                    "name": "PI_CODING_AGENT_SESSION_DIR",
                    "value": "",
                    "sensitive": false,
                },
            ],
            "config": {},
        }),
    );
    instances
}

fn write_transcript(host: &Host, relative: &str, contents: &str, mtime_ms: i64) {
    write_file(
        Path::new(&host.root),
        &json!({
            "path": format!("home/{relative}"),
            "text": contents,
            "mtimeMs": mtime_ms as u64,
        }),
    );
}

#[cfg(windows)]
fn set_mtime(path: &Path, mtime_ms: u64) {
    use std::os::windows::fs::OpenOptionsExt as _;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    let file = fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(0x0200_0000)
        .open(path)
        .unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_millis(mtime_ms))
        .unwrap();
}

#[cfg(not(windows))]
fn set_mtime(path: &Path, mtime_ms: u64) {
    let file = File::open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_millis(mtime_ms))
        .unwrap();
}

fn set_folder_mtime(host: &Host, relative: &str, mtime_ms: i64) {
    set_mtime(
        Path::new(&at(host, relative)),
        u64::try_from(mtime_ms).unwrap(),
    );
}

fn claude_session_line(cwd: &str) -> String {
    format!(
        "{}\n{}\n",
        json!({ "type": "user", "cwd": cwd, "sessionId": "s1" }),
        json!({ "type": "assistant" })
    )
}

fn codex_rollout_line(cwd: &str) -> String {
    format!(
        "{}\n",
        json!({
            "timestamp": "2026-01-01T00:00:00.000Z",
            "type": "session_meta",
            "payload": { "id": "r1", "cwd": cwd },
        })
    )
}

fn push_line(contents: &mut String, record: Value) {
    if !contents.is_empty() {
        contents.push('\n');
    }
    contents.push_str(&record.to_string());
}

fn make_pi_tool_result_transcript(session_id: &str, cwd: &str, record_count: usize) -> String {
    let mut contents = String::new();
    push_line(
        &mut contents,
        json!({ "type": "session", "version": 3, "id": session_id, "cwd": cwd }),
    );
    push_line(
        &mut contents,
        json!({
            "type": "message",
            "id": "e0",
            "parentId": null,
            "message": { "role": "user", "content": "Imported prompt" },
        }),
    );
    for index in 0..record_count.saturating_sub(2) {
        push_line(
            &mut contents,
            json!({
                "type": "message",
                "id": format!("e{}", index + 1),
                "parentId": format!("e{index}"),
                "message": { "role": "toolResult", "content": "Tool output" },
            }),
        );
    }
    contents
}

fn tag(outcome: &AgentSessionRecentThread) -> &'static str {
    match outcome {
        AgentSessionRecentThread::Importable { .. } => "Importable",
        AgentSessionRecentThread::AlreadyImported { .. } => "AlreadyImported",
        AgentSessionRecentThread::Duplicate { .. } => "Duplicate",
        AgentSessionRecentThread::Skipped => "Skipped",
    }
}

fn summary(outcomes: &[AgentSessionRecentThread]) -> Vec<String> {
    outcomes
        .iter()
        .map(|outcome| match outcome {
            AgentSessionRecentThread::Importable { thread, .. } => {
                thread.provider_session_id.clone()
            }
            other => tag(other).to_owned(),
        })
        .collect()
}

fn importable_sources(outcomes: &[AgentSessionRecentThread]) -> Vec<AgentSessionImportSource> {
    outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            AgentSessionRecentThread::Importable { source, .. } => Some(source.clone()),
            _ => None,
        })
        .collect()
}

async fn set_imported_runtime(
    host: &Host,
    provider_instance_id: &str,
    cwd: &str,
    sources: &[AgentSessionImportSource],
) {
    let payload = json!({ "cwd": cwd, "importedTranscripts": sources }).to_string();
    let thread_id = format!("import:{provider_instance_id}:test");
    let provider = provider_instance_id.to_owned();
    host.fixture
        .deps
        .sql
        .run(|connection| {
            connection
                .execute(
                    "DELETE FROM provider_session_runtime WHERE thread_id = ?1",
                    rusqlite::params![thread_id],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO provider_session_runtime
                       (thread_id, provider_name, adapter_key, runtime_mode, status,
                        last_seen_at, resume_cursor_json, runtime_payload_json,
                        provider_instance_id)
                     VALUES (?1, ?2, ?3, 'full-access', 'stopped',
                        '2026-01-01T00:00:00.000Z', NULL, ?4, ?5)",
                    rusqlite::params![thread_id, provider, provider, payload, provider],
                )
                .unwrap();
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_a_complete_transcript_record_at_the_exact_chunk_boundary() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    let record = claude_session_line(&workspace)
        .lines()
        .next()
        .unwrap()
        .to_owned();
    let prefix = r#"{"padding":""#;
    let suffix = format!("\",{}", &record[1..]);
    let fill = 32 * 1024 - prefix.len() - suffix.len();
    let contents = format!("{prefix}{}{suffix}", "x".repeat(fill));
    assert_eq!(contents.len(), 32 * 1024);
    write_transcript(
        &host,
        ".claude/projects/-exact/session.jsonl",
        &contents,
        millis("2026-01-01T00:00:00.000Z"),
    );

    let result = host.scanner.scan().await.unwrap().unwrap();
    let paths: Vec<_> = result["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|candidate| candidate["path"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(paths, vec![workspace]);
}

#[tokio::test(flavor = "multi_thread")]
async fn skips_malformed_transcripts_without_failing_the_scan() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    write_transcript(
        &host,
        ".claude/projects/-broken/a.jsonl",
        "not json at all\n",
        millis("2026-05-01T00:00:00.000Z"),
    );
    write_transcript(
        &host,
        ".claude/projects/-no-cwd/a.jsonl",
        "{\"type\":\"summary\"}\n",
        millis("2026-05-02T00:00:00.000Z"),
    );
    write_transcript(
        &host,
        ".claude/projects/-good/a.jsonl",
        &claude_session_line(&workspace),
        millis("2026-05-03T00:00:00.000Z"),
    );

    let result = host.scanner.scan().await.unwrap().unwrap();
    let title = Path::new(&workspace)
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        result["candidates"],
        json!([{
            "path": workspace,
            "title": title,
            "sources": ["claudeAgent"],
            "threadCount": 1,
            "lastActiveAt": "2026-05-03T00:00:00.000Z",
            "alreadyImported": false,
            "git": null,
        }])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn keeps_codex_rollout_cwds_when_the_codex_state_database_is_unreadable() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    write_transcript(
        &host,
        ".codex/sessions/2026/05/03/rollout-2026-05-03T00-00-00-019a5f00-0000-7000-8000-00000000000a.jsonl",
        &codex_rollout_line(&workspace),
        millis("2026-05-03T00:00:00.000Z"),
    );
    write_transcript(
        &host,
        ".codex/state_5.sqlite",
        "not a database",
        millis("2026-01-01T00:00:00.000Z"),
    );

    let result = host.scanner.scan().await.unwrap().unwrap();
    let candidates: Vec<_> = result["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|candidate| {
            json!({ "path": candidate["path"], "threadCount": candidate["threadCount"] })
        })
        .collect();
    assert_eq!(
        candidates,
        vec![json!({ "path": workspace, "threadCount": 1 })]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn skips_a_rewound_codex_rollout_whose_inherited_history_is_unavailable() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    let thread_id = "019a0000-0000-7000-8000-000000000001";
    let rollout_id = "019a0000-0000-7000-8000-000000000002";
    write_transcript(
        &host,
        &format!(
            ".codex/sessions/2026/08/24/rollout-2026-08-24T11-00-00-{thread_id}_{rollout_id}.jsonl"
        ),
        &json!({
            "type": "session_meta",
            "payload": {
                "id": thread_id,
                "cwd": workspace,
                "history_mode": "paginated",
                "history_base": {
                    "thread_id": thread_id,
                    "end_ordinal_exclusive": 3,
                    "end_byte_offset": 512,
                },
            },
        })
        .to_string(),
        NOW_MS,
    );

    let outcomes = recent(&host, &workspace, Vec::new()).await;
    assert!(matches!(
        outcomes.as_slice(),
        [AgentSessionRecentThread::Skipped]
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn skips_excessive_records_without_blocking_an_older_valid_transcript() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    for (session_id, record_count, mtime_ms) in [
        ("excessive", 100_001, NOW_MS),
        ("older", 100_000, NOW_MS - 1_000),
    ] {
        write_transcript(
            &host,
            &format!(".claude/pi-agent/sessions/--workspace--/{session_id}.jsonl"),
            &make_pi_tool_result_transcript(session_id, &workspace, record_count),
            mtime_ms,
        );
    }

    let outcomes = recent(&host, &workspace, Vec::new()).await;
    assert_eq!(summary(&outcomes), vec!["Skipped", "older"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_a_claude_session_whose_first_prompt_carries_an_image_over_1_mib() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    let session_id = "large-image-session";
    let contents = [
        json!({ "type": "queue-operation", "operation": "enqueue", "sessionId": session_id }),
        json!({ "type": "queue-operation", "operation": "dequeue", "sessionId": session_id }),
        json!({
            "type": "user",
            "cwd": workspace,
            "sessionId": session_id,
            "timestamp": "2026-08-24T10:00:00.000Z",
            "message": {
                "role": "user",
                "content": [
                    { "type": "text", "text": "Look at this screenshot" },
                    {
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": "image/png",
                            "data": "A".repeat(1_100 * 1024),
                        },
                    },
                ],
            },
        }),
        json!({
            "type": "assistant",
            "sessionId": session_id,
            "timestamp": "2026-08-24T10:01:00.000Z",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": "Done" }] },
        }),
    ]
    .iter()
    .map(|record| record.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    write_transcript(
        &host,
        &format!(".claude/projects/-large-image/{session_id}.jsonl"),
        &contents,
        NOW_MS - 60 * 60 * 1000,
    );

    let outcomes = recent(&host, &workspace, Vec::new()).await;
    assert_eq!(summary(&outcomes), vec![session_id]);
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_every_transcript_that_fits_the_per_file_record_limit() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    for (index, record_count) in [20_000, 20_000, 20_000, 58_000].into_iter().enumerate() {
        let session_id = format!("session-{index}");
        write_transcript(
            &host,
            &format!(".claude/pi-agent/sessions/--workspace--/{index}.jsonl"),
            &make_pi_tool_result_transcript(&session_id, &workspace, record_count),
            NOW_MS - i64::try_from(index).unwrap() * 1_000,
        );
    }

    let outcomes = recent(&host, &workspace, Vec::new()).await;
    assert_eq!(
        summary(&outcomes),
        vec!["session-0", "session-1", "session-2", "session-3"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ignores_sessions_without_visible_messages_without_spending_the_import_budget() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    let mut transcripts: Vec<(String, String)> = Vec::new();
    for index in 0..100 {
        let (path, records) = if index % 2 == 0 {
            (
                format!(".codex/sessions/2026/08/24/rollout-empty-{index}.jsonl"),
                vec![
                    json!({
                        "type": "session_meta",
                        "payload": {
                            "id": format!("codex-empty-{index}"),
                            "cwd": workspace,
                            "source": "vscode",
                        },
                    }),
                    json!({
                        "type": "event_msg",
                        "payload": {
                            "type": "thread_settings_applied",
                            "thread_settings": { "cwd": workspace },
                        },
                    }),
                ],
            )
        } else {
            (
                format!(".claude/projects/-slug/claude-empty-{index}.jsonl"),
                vec![
                    json!({
                        "type": "system",
                        "subtype": "informational",
                        "content": "Status",
                        "cwd": workspace,
                    }),
                    json!({
                        "type": "user",
                        "isMeta": true,
                        "message": {
                            "role": "user",
                            "content": "<local-command-caveat>Caveat</local-command-caveat>",
                        },
                        "cwd": workspace,
                    }),
                ],
            )
        };
        let contents = records
            .iter()
            .map(|record| record.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        transcripts.push((path, contents));
    }
    transcripts.push((
        ".codex/sessions/2026/08/24/rollout-unusable.jsonl".to_owned(),
        [
            json!({ "type": "turn_context", "payload": { "cwd": workspace } }),
            json!({
                "type": "event_msg",
                "payload": { "type": "user_message", "message": "Import this prompt" },
            }),
        ]
        .iter()
        .map(|record| record.to_string())
        .collect::<Vec<_>>()
        .join("\n"),
    ));
    transcripts.push((
        ".codex/sessions/2026/08/24/rollout-real.jsonl".to_owned(),
        [
            json!({
                "type": "session_meta",
                "payload": { "id": "real-session", "cwd": workspace },
            }),
            json!({
                "type": "event_msg",
                "payload": { "type": "user_message", "message": "Import this prompt" },
            }),
        ]
        .iter()
        .map(|record| record.to_string())
        .collect::<Vec<_>>()
        .join("\n"),
    ));
    for (index, (path, contents)) in transcripts.iter().enumerate() {
        write_transcript(
            &host,
            path,
            contents,
            NOW_MS - i64::try_from(index).unwrap() * 60_000,
        );
    }

    let outcomes = recent(&host, &workspace, Vec::new()).await;
    assert_eq!(summary(&outcomes), vec!["Skipped", "real-session"]);
}

fn claude_project_path(host: &Host, session_id: &str) -> String {
    transcript_path(host, &format!(".claude/projects/p/{session_id}.jsonl"))
}

#[tokio::test(flavor = "multi_thread")]
async fn repeated_imports_reach_older_transcripts_behind_already_imported_ones() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    let session_ids: Vec<String> = (0..102)
        .map(|index| format!("00000000-0000-4000-8000-{index:012}"))
        .collect();
    for (index, session_id) in session_ids.iter().enumerate() {
        let record = json!({
            "type": "user",
            "cwd": workspace,
            "sessionId": session_id,
            "timestamp": "2026-08-23T12:00:00.000Z",
            "message": { "role": "user", "content": format!("Prompt {index}") },
        });
        let contents = format!("{}{}\n", "{}\n".repeat(999), record);
        write_transcript(
            &host,
            &format!(".claude/projects/p/{session_id}.jsonl"),
            &contents,
            NOW_MS - i64::try_from(index + 1).unwrap() * 60_000,
        );
    }

    let mut completed: Vec<AgentSessionImportSource> = Vec::new();
    for _ in 0..10 {
        set_imported_runtime(&host, "claudeAgent", &workspace, &completed).await;
        let outcomes = recent(&host, &workspace, completed.clone()).await;
        let added = importable_sources(&outcomes);
        if added.is_empty() {
            break;
        }
        completed.extend(added);
    }
    let mut imported: Vec<_> = completed
        .iter()
        .map(|source| source.provider_session_id.clone())
        .collect();
    imported.sort();
    assert_eq!(imported, session_ids);
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_projects_whose_transcripts_sit_behind_already_imported_ones() {
    let host = empty_host().await;
    let imported = workspace(&host, "imported");
    let hidden = workspace(&host, "hidden");
    let hidden_session_id = "00000000-0000-4000-8000-000000000100";
    for index in 0..101 {
        let session_id = format!("00000000-0000-4000-8000-{index:012}");
        let cwd = if index == 100 { &hidden } else { &imported };
        let record = json!({
            "type": "user",
            "cwd": cwd,
            "sessionId": session_id,
            "message": { "role": "user", "content": format!("Prompt {index}") },
        });
        let contents = format!("{}{}\n", "{}\n".repeat(999), record);
        write_transcript(
            &host,
            &format!(".claude/projects/p/{session_id}.jsonl"),
            &contents,
            NOW_MS - i64::from(index + 1) * 60_000,
        );
    }

    let before = host.scanner.scan().await.unwrap().unwrap();
    let before_paths: Vec<_> = before["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|candidate| candidate["path"].clone())
        .collect();
    assert_eq!(before_paths, vec![json!(imported)]);

    let outcomes = recent(&host, &imported, Vec::new()).await;
    let sources = importable_sources(&outcomes);
    let newest = sources.first().unwrap().clone();
    let mut completed = sources;
    let mut fake = newest;
    fake.provider_session_id = hidden_session_id.to_owned();
    fake.file_path = claude_project_path(&host, hidden_session_id);
    completed.push(fake);
    set_imported_runtime(&host, "claudeAgent", &imported, &completed).await;

    let after = host.scanner.scan().await.unwrap().unwrap();
    let after_paths: Vec<_> = after["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|candidate| candidate["path"].clone())
        .collect();
    assert_eq!(after_paths, vec![json!(imported), json!(hidden)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_long_claude_tool_history_with_metadata_from_discarded_records() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    let later_cwd = path_join(&workspace, "later-cwd");
    let record = |fields: Value| -> Value {
        let mut object = fields.as_object().unwrap().clone();
        object.insert("sessionId".to_owned(), json!("first-session"));
        Value::Object(object)
    };
    let tool_result = record(json!({
        "type": "user",
        "cwd": later_cwd,
        "message": {
            "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "ok" }],
        },
    }));
    let command_output = record(json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": "<local-command-stdout>Compacted</local-command-stdout>",
        },
    }));
    let mut contents = String::new();
    push_line(
        &mut contents,
        record(json!({ "type": "attachment", "cwd": workspace, "aiTitle": "Old title" })),
    );
    push_line(&mut contents, command_output.clone());
    push_line(
        &mut contents,
        record(json!({
            "type": "user",
            "message": { "role": "user", "content": "First prompt" },
        })),
    );
    push_line(
        &mut contents,
        record(json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "model": "claude-opus-5-5",
                "content": "First reply",
            },
        })),
    );
    for _ in 0..200 {
        push_line(&mut contents, command_output.clone());
    }
    for _ in 0..20_000 {
        push_line(&mut contents, tool_result.clone());
    }
    push_line(
        &mut contents,
        record(json!({
            "type": "user",
            "message": { "role": "user", "content": "Latest prompt" },
        })),
    );
    push_line(
        &mut contents,
        record(json!({
            "type": "attachment",
            "attachment": {
                "type": "queued_command",
                "prompt": "Sent mid-turn",
                "commandMode": "prompt",
            },
        })),
    );
    push_line(
        &mut contents,
        record(json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-5-5",
                "content": [{ "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {} }],
            },
        })),
    );
    push_line(
        &mut contents,
        record(json!({ "type": "custom-title", "customTitle": "Renamed conversation" })),
    );
    push_line(
        &mut contents,
        record(json!({ "type": "ai-title", "aiTitle": "Newest title" })),
    );
    let mut latest = record(json!({ "type": "attachment" }));
    latest["sessionId"] = json!("latest-session");
    push_line(&mut contents, latest);
    write_transcript(
        &host,
        ".claude/projects/-slug/long-session.jsonl",
        &contents,
        NOW_MS,
    );

    let outcomes = recent(&host, &workspace, Vec::new()).await;
    let [AgentSessionRecentThread::Importable { thread, .. }] = outcomes.as_slice() else {
        panic!("{outcomes:?}");
    };
    assert_eq!(thread.provider_session_id, "latest-session");
    assert_eq!(thread.title, "Renamed conversation");
    assert_eq!(thread.model.as_deref(), Some("claude-sonnet-5-5"));
    let messages: Vec<_> = thread
        .messages
        .iter()
        .map(|message| (message.role.as_str(), message.text.as_str()))
        .collect();
    assert_eq!(
        messages,
        vec![
            ("user", "First prompt"),
            ("assistant", "First reply"),
            ("user", "Latest prompt"),
            ("user", "Sent mid-turn"),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_a_claude_prompt_sent_while_claude_was_working() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    let mut contents = String::new();
    push_line(
        &mut contents,
        json!({
            "type": "user",
            "sessionId": "mid-turn",
            "cwd": workspace,
            "message": { "role": "user", "content": "Run the tests" },
        }),
    );
    push_line(
        &mut contents,
        json!({
            "type": "attachment",
            "sessionId": "mid-turn",
            "attachment": {
                "type": "queued_command",
                "prompt": "Also fix the lint errors",
                "commandMode": "prompt",
            },
        }),
    );
    push_line(
        &mut contents,
        json!({
            "type": "attachment",
            "sessionId": "mid-turn",
            "attachment": {
                "type": "queued_command",
                "prompt": "<task-notification>done</task-notification>",
                "commandMode": "task-notification",
            },
        }),
    );
    push_line(
        &mut contents,
        json!({
            "type": "assistant",
            "sessionId": "mid-turn",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-5",
                "content": [{ "type": "text", "text": "Tests pass and lint is fixed" }],
            },
        }),
    );
    write_transcript(
        &host,
        ".claude/projects/-slug/mid-turn.jsonl",
        &contents,
        NOW_MS,
    );

    let outcomes = recent(&host, &workspace, Vec::new()).await;
    let [AgentSessionRecentThread::Importable { thread, .. }] = outcomes.as_slice() else {
        panic!("{outcomes:?}");
    };
    let messages: Vec<_> = thread
        .messages
        .iter()
        .map(|message| (message.role.as_str(), message.text.as_str()))
        .collect();
    assert_eq!(
        messages,
        vec![
            ("user", "Run the tests"),
            ("user", "Also fix the lint errors"),
            ("assistant", "Tests pass and lint is fixed"),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_long_claude_history_beyond_the_selected_history_and_record_limits() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    let long_text = "x".repeat(64 * 1024);
    let middle_count = 600;
    let mut contents = String::new();
    push_line(
        &mut contents,
        json!({
            "type": "user",
            "cwd": workspace,
            "sessionId": "claude-long",
            "message": { "role": "user", "content": "First prompt" },
        }),
    );
    for index in 0..middle_count {
        let role = if index % 2 == 0 { "assistant" } else { "user" };
        push_line(
            &mut contents,
            json!({
                "type": role,
                "sessionId": "claude-long",
                "message": { "role": role, "content": long_text.clone() },
            }),
        );
    }
    for _ in 0..100_000 {
        push_line(&mut contents, json!({}));
    }
    push_line(
        &mut contents,
        json!({
            "type": "user",
            "sessionId": "claude-long",
            "message": { "role": "user", "content": "Latest prompt" },
        }),
    );
    write_transcript(
        &host,
        ".claude/projects/-slug/claude-long.jsonl",
        &contents,
        NOW_MS - 60_000,
    );

    let outcomes = recent(&host, &workspace, Vec::new()).await;
    assert_eq!(
        outcomes.iter().map(tag).collect::<Vec<_>>(),
        vec!["Importable"]
    );
    let [AgentSessionRecentThread::Importable { thread, .. }] = outcomes.as_slice() else {
        panic!("{outcomes:?}");
    };
    assert_eq!(thread.messages.first().unwrap().role.as_str(), "user");
    assert_eq!(thread.messages.first().unwrap().text, "First prompt");
    assert_eq!(thread.messages.last().unwrap().role.as_str(), "user");
    assert_eq!(thread.messages.last().unwrap().text, "Latest prompt");
    assert_eq!(thread.messages.len(), 200);
    assert_eq!(thread.omitted_message_count, middle_count + 2 - 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_a_late_first_claude_prompt_once_when_older_replies_are_dropped() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    let mut contents = String::new();
    push_line(
        &mut contents,
        json!({ "type": "attachment", "sessionId": "late-prompt", "cwd": workspace }),
    );
    for index in 0..250 {
        let role = if index < 60 || index % 2 == 1 {
            "assistant"
        } else {
            "user"
        };
        push_line(
            &mut contents,
            json!({
                "type": role,
                "sessionId": "late-prompt",
                "message": { "role": role, "content": format!("{role} {index}") },
            }),
        );
    }
    write_transcript(
        &host,
        ".claude/projects/-slug/late-prompt.jsonl",
        &contents,
        NOW_MS - 60_000,
    );

    let outcomes = recent(&host, &workspace, Vec::new()).await;
    let [AgentSessionRecentThread::Importable { thread, .. }] = outcomes.as_slice() else {
        panic!("{outcomes:?}");
    };
    let first = thread.messages.first().unwrap();
    assert_eq!(first.role.as_str(), "assistant");
    assert_eq!(first.text, "assistant 50");
    assert_eq!(thread.messages.len(), 200);
    assert_eq!(thread.messages.last().unwrap().text, "assistant 249");
}

#[tokio::test(flavor = "multi_thread")]
async fn finds_the_newest_claude_sessions_in_a_large_home_beside_empty_ones() {
    let host = empty_host().await;
    let recent_workspace = workspace(&host, "recent");
    let older_workspace = workspace(&host, "older");
    let folder_count = 12_000;
    let recent_count = 40;
    let newest_ms = millis("2026-03-01T00:00:00.000Z");
    for index in 0..folder_count {
        let age = (index * 7_919) % folder_count;
        let cwd = if age < recent_count {
            &recent_workspace
        } else {
            &older_workspace
        };
        let relative = format!(".claude/projects/-slug-{index}/session-{index}.jsonl");
        let mtime_ms = newest_ms - i64::from(age) * 60_000;
        write_transcript(&host, &relative, &claude_session_line(cwd), mtime_ms);
        set_folder_mtime(
            &host,
            &format!("home/.claude/projects/-slug-{index}"),
            mtime_ms,
        );
    }
    let mut extras = base_provider_instances(&host);
    for index in 0..40 {
        let home_path = at(&host, &format!("home/claude-empty-{index}"));
        fs::create_dir_all(&home_path).unwrap();
        extras.insert(
            format!("claude-empty-{index}"),
            json!({
                "driver": "claudeAgent",
                "enabled": true,
                "config": { "homePath": home_path },
            }),
        );
    }
    host.fixture
        .settings
        .update(json!({ "providerInstances": extras }));

    let result = host.scanner.scan().await.unwrap().unwrap();
    let candidate = result["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["path"] == json!(recent_workspace))
        .unwrap_or_else(|| panic!("{result:?}"));
    assert_eq!(candidate["threadCount"], json!(recent_count));
}

#[tokio::test(flavor = "multi_thread")]
async fn passes_budget_a_home_frees_while_rescanning_to_the_homes_still_short() {
    let host = empty_host().await;
    let older_workspace = workspace(&host, "older");
    let last_workspace = workspace(&host, "last");
    let newest_ms = millis("2026-03-01T00:00:00.000Z");
    let medium_home = at(&host, "home/claude-medium");
    let large_home = at(&host, "home/claude-large");
    let write_sessions = |base: &str, relative: &str, count: usize, cwd: &str, age_ms: i64| {
        let directory = path_resolve(&[&path_join(base, relative)]);
        fs::create_dir_all(&directory).unwrap();
        let mtime_ms = newest_ms - age_ms;
        for index in 0..count {
            let path = path_resolve(&[&path_join(&directory, &format!("session-{index}.jsonl"))]);
            fs::write(&path, claude_session_line(cwd)).unwrap();
            let written = File::options().write(true).open(&path).unwrap();
            written
                .set_modified(UNIX_EPOCH + Duration::from_millis(u64::try_from(mtime_ms).unwrap()))
                .unwrap();
        }
    };
    write_sessions(
        &medium_home,
        "projects/-medium",
        8_000,
        &older_workspace,
        60_000,
    );
    write_sessions(
        &large_home,
        "projects/-bulk",
        11_000,
        &older_workspace,
        60_000,
    );
    write_sessions(&large_home, "projects/-last", 1, &last_workspace, 0);
    let old_seconds = newest_ms - 3_600_000;
    set_folder_mtime(&host, "home/claude-large/projects/-last", old_seconds);

    let mut instances = base_provider_instances(&host);
    instances.insert(
        "claude-large".to_owned(),
        json!({
            "driver": "claudeAgent",
            "enabled": true,
            "config": { "homePath": large_home },
        }),
    );
    instances.insert(
        "claude-medium".to_owned(),
        json!({
            "driver": "claudeAgent",
            "enabled": true,
            "config": { "homePath": medium_home },
        }),
    );
    host.fixture
        .settings
        .update(json!({ "providerInstances": instances }));

    let result = host.scanner.scan().await.unwrap().unwrap();
    let candidate = result["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["path"] == json!(last_workspace))
        .unwrap_or_else(|| panic!("{result:?}"));
    assert_eq!(candidate["threadCount"], json!(1));
}

async fn rechecks_snapshot_cwd_after_replacement(source: &str) {
    let mut replacements = vec!["same root", "other root", "other then same"];
    if cfg!(unix) {
        replacements.push("symlink alias");
    }
    for replacement in replacements {
        let host = empty_host().await;
        let original = workspace(&host, "original");
        let other = workspace(&host, "other");
        let alias = at(&host, "workspaces/alias");
        if replacement == "symlink alias" {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&original, &alias).unwrap();
        }
        let relative = if source == "codex" {
            ".codex/sessions/2026/08/24/rollout-replaced.jsonl".to_owned()
        } else {
            ".claude/projects/p/replaced.jsonl".to_owned()
        };
        let make_contents = |cwd: &str, text: &str, later_cwd: Option<&str>| {
            let mut records = if source == "codex" {
                vec![
                    json!({
                        "type": "session_meta",
                        "payload": { "id": "replacement-session", "cwd": cwd },
                    }),
                    json!({
                        "type": "event_msg",
                        "payload": { "type": "user_message", "message": text },
                    }),
                ]
            } else {
                vec![json!({
                    "type": "user",
                    "cwd": cwd,
                    "sessionId": "replacement-session",
                    "message": { "content": text },
                })]
            };
            if let Some(later_cwd) = later_cwd {
                records.push(json!({ "cwd": later_cwd }));
            }
            records
                .iter()
                .map(|record| record.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        write_transcript(
            &host,
            &relative,
            &make_contents(&original, "Original prompt", None),
            NOW_MS,
        );
        let scan = host.scanner.scan().await.unwrap().unwrap();
        let paths: Vec<_> = scan["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|candidate| candidate["path"].clone())
            .collect();
        assert_eq!(paths, vec![json!(original)], "{source} {replacement}");
        let replacement_cwd = match replacement {
            "symlink alias" => alias.as_str(),
            "same root" => original.as_str(),
            _ => other.as_str(),
        };
        let later_cwd = (replacement == "other then same").then_some(original.as_str());
        let file_path = transcript_path(&host, &relative);
        fs::remove_file(&file_path).unwrap();
        write_transcript(
            &host,
            &relative,
            &make_contents(replacement_cwd, "Replacement prompt", later_cwd),
            NOW_MS,
        );
        let outcomes = recent(&host, &original, Vec::new()).await;
        if replacement == "same root" || replacement == "symlink alias" {
            let [AgentSessionRecentThread::Importable { thread, .. }] = outcomes.as_slice() else {
                panic!("{source} {replacement}: {outcomes:?}");
            };
            assert_eq!(
                thread.messages[0].text, "Replacement prompt",
                "{source} {replacement}"
            );
        } else {
            assert!(
                matches!(outcomes.as_slice(), [AgentSessionRecentThread::Skipped]),
                "{source} {replacement}: {outcomes:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rechecks_claude_snapshot_cwd_after_replacement() {
    rechecks_snapshot_cwd_after_replacement("claudeAgent").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rechecks_codex_snapshot_cwd_after_replacement() {
    rechecks_snapshot_cwd_after_replacement("codex").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn skips_growth_during_reading_without_exceeding_reserved_bytes() {
    let host = empty_host().await;
    let workspace = workspace(&host, "workspace");
    let relative = ".codex/sessions/2026/08/24/rollout-growing.jsonl";
    let mut contents = String::new();
    push_line(
        &mut contents,
        json!({
            "type": "session_meta",
            "payload": { "id": "growing-session", "cwd": workspace },
        }),
    );
    push_line(
        &mut contents,
        json!({
            "type": "event_msg",
            "payload": {
                "type": "user_message",
                "message": "Do not import a changing file",
            },
        }),
    );
    write_transcript(&host, relative, &contents, NOW_MS);
    opened::change_once("rollout-growing.jsonl", |path| {
        let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(b"{\"type\":\"progress\"}\n").unwrap();
    });
    let outcomes = recent(&host, &workspace, Vec::new()).await;
    assert!(!opened::is_pending());
    assert!(
        matches!(outcomes.as_slice(), [AgentSessionRecentThread::Skipped]),
        "{outcomes:?}"
    );
}
