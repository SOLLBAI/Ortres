//! Replays rust/fixtures/golden/agentSessions.scan, which `rust-agent-sessions-golden.ts` recorded
//! from Node's scanner, over the same files.

use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use pretty_assertions::assert_eq;
use ruzstd::encoding::{CompressionLevel, compress_to_vec};

use super::files::ScannerFolders;
use super::*;
use crate::project::agent_session_importer::inputs::AgentSessionThread;
use crate::project::project_service::test_fixture::Fixture;
use crate::source_control::source_control_definitions::source_control_definitions;
use crate::without_node::work_history_homes::with_plain_homes;

mod limits;

const CASES: &str = include_str!("../../../../../fixtures/golden/agentSessions.scan/cases.json");
const RECORDED: &str =
    include_str!("../../../../../fixtures/golden/agentSessions.scan/node.ndjson");

fn write_file(root: &Path, file: &Value) {
    let path = file["path"].as_str().unwrap();
    let target = root.join(path);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    let mut contents = file["text"].as_str().unwrap_or_default().to_owned();
    for number in 0..file["repeat"].as_u64().unwrap_or(1) {
        for record in file["records"].as_array().into_iter().flatten() {
            let line = record
                .as_str()
                .map_or_else(|| record.to_string(), str::to_owned);
            contents += &line.replace("{n}", &number.to_string());
            contents.push('\n');
        }
    }
    let bytes = if path.ends_with(".zst") {
        compress_to_vec(contents.as_bytes(), CompressionLevel::Fastest)
    } else {
        contents.into_bytes()
    };
    fs::write(&target, bytes).unwrap();
    let modified = UNIX_EPOCH + Duration::from_millis(file["mtimeMs"].as_u64().unwrap());
    let written = File::options().write(true).open(&target).unwrap();
    written.set_modified(modified).unwrap();
}

struct Host {
    fixture: Fixture,
    scanner: SessionScanner,
    root: String,
    _directory: tempfile::TempDir,
}

/// The recorded host. A test's own process home is not the recorded one, so `~` is written out in
/// the instances.
async fn host(cases: &Value) -> Host {
    let directory = tempfile::tempdir().unwrap();
    let root = files::real_path_of(directory.path().to_str().unwrap());
    let home = Path::new(&root).join("home").to_str().unwrap().to_owned();
    for file in cases["files"].as_array().unwrap() {
        write_file(Path::new(&root), file);
    }
    let state = Path::new(&home).join(".codex").join("state_5.sqlite");
    let state = rusqlite::Connection::open(state).unwrap();
    for statement in cases["codexState"].as_array().unwrap() {
        state.execute_batch(statement.as_str().unwrap()).unwrap();
    }
    drop(state);

    let fixture = Fixture::new();
    for project in cases["projects"].as_array().unwrap() {
        let (id, workspace_root) = (&project["id"], &project["workspaceRoot"]);
        let (id, workspace_root) = (id.as_str().unwrap(), workspace_root.as_str().unwrap());
        fixture
            .execute(&format!(
                "INSERT INTO projection_projects
                   (project_id, title, workspace_root, scripts_json, created_at, updated_at)
                 VALUES ('{id}', 'Project', '{workspace_root}', '[]',
                   '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')"
            ))
            .await;
    }
    let at_home = json!(format!("{home}/")).to_string();
    let instances = cases["providerInstances"].to_string();
    let instances = instances.replace("\"~/", at_home.strip_suffix('"').unwrap());
    let instances: Value = serde_json::from_str(&instances).unwrap();
    fixture
        .settings
        .update(json!({ "enableAgentHistoryImport": true, "providerInstances": instances }));

    let now = cases["nowMs"].as_i64().unwrap();
    let base_dir = format!("{home}/.ortres");
    let folders = ScannerFolders {
        worktrees_dir: format!("{base_dir}/worktrees"),
        base_dir,
        temporary: files::temporary_directory(),
        home,
    };
    let definitions = Arc::new(source_control_definitions().unwrap());
    let scanner = SessionScanner::new(
        Arc::clone(&fixture.settings) as Arc<dyn ServerSettingsService>,
        fixture.deps.sql.clone(),
        Folders::new(folders, definitions, Arc::new(move || now)),
    );
    Host {
        fixture,
        scanner,
        root,
        _directory: directory,
    }
}

fn thread(thread: &AgentSessionThread) -> Value {
    let messages = thread.messages.iter().map(|message| {
        json!({
            "role": message.role.as_str(),
            "text": message.text,
            "createdAt": message.created_at,
        })
    });
    json!({
        "source": thread.source,
        "providerInstanceId": thread.provider_instance_id,
        "providerSessionId": thread.provider_session_id,
        "title": thread.title,
        "model": thread.model,
        "createdAt": thread.created_at,
        "updatedAt": thread.updated_at,
        "messages": messages.collect::<Vec<_>>(),
        "omittedMessageCount": thread.omitted_message_count,
    })
}

fn source(source: &AgentSessionImportSource) -> Value {
    let is_compressed = source.file_path.ends_with(".zst");
    json!({
        "filePath": source.file_path,
        "size": if is_compressed { 0 } else { source.size },
        "mtimeMs": source.mtime_ms.map(|millis| millis as i64),
        "provider": source.provider,
        "providerInstanceId": source.provider_instance_id,
        "providerSessionId": source.provider_session_id,
    })
}

fn outcome(outcome: &AgentSessionRecentThread) -> Value {
    match outcome {
        AgentSessionRecentThread::Importable {
            thread: imported,
            source: from,
            worktree,
        } => json!({
            "_tag": "Importable",
            "thread": thread(imported),
            "source": source(from),
            "worktree": worktree.as_ref().map(|worktree| {
                json!({ "path": worktree.path, "branch": worktree.branch })
            }),
        }),
        AgentSessionRecentThread::AlreadyImported { source: from } => {
            json!({ "_tag": "AlreadyImported", "source": source(from) })
        }
        AgentSessionRecentThread::Duplicate { source: from } => {
            json!({ "_tag": "Duplicate", "source": source(from) })
        }
        AgentSessionRecentThread::Skipped => json!({ "_tag": "Skipped" }),
    }
}

/// As the recording leaves out what differs between two copies of the files.
fn redact(value: Value, root: &str) -> Value {
    match value {
        Value::String(text) => json!(text.replace(root, "<root>").replace('\\', "/")),
        Value::Array(items) => items.into_iter().map(|item| redact(item, root)).collect(),
        Value::Object(fields) => {
            let fields = fields.into_iter();
            Value::Object(
                fields
                    .map(|(key, value)| (key, redact(value, root)))
                    .collect(),
            )
        }
        other => other,
    }
}

async fn recent(
    host: &Host,
    workspace_root: &str,
    completed: Vec<AgentSessionImportSource>,
) -> Vec<AgentSessionRecentThread> {
    let found = host
        .scanner
        .recent_threads(workspace_root.to_owned(), completed);
    let found: Vec<RecentThread> = found.collect().await;
    found.into_iter().map(Result::unwrap).collect()
}

fn recorded() -> impl Iterator<Item = Value> {
    RECORDED
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
}

fn told(outcomes: &[AgentSessionRecentThread], root: &str) -> Value {
    redact(outcomes.iter().map(outcome).collect(), root)
}

#[tokio::test(flavor = "multi_thread")]
async fn finds_and_reads_what_node_does() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let host = host(&cases).await;
    let mut completed = Vec::new();
    let mut replayed = 0;
    for case in recorded() {
        replayed += 1;
        let workspace_root = case["workspaceRoot"].as_str().unwrap_or_default();
        match case["name"].as_str().unwrap() {
            "scan" => {
                let answer = host.scanner.scan().await.unwrap().unwrap();
                // Compared as text, which holds the order of the keys too.
                assert_eq!(
                    redact(answer, &host.root).to_string(),
                    case["answer"].to_string()
                );
            }
            "recent" => {
                let outcomes = recent(&host, workspace_root, Vec::new()).await;
                assert_eq!(
                    told(&outcomes, &host.root),
                    case["outcomes"],
                    "{workspace_root}"
                );
                let sources = outcomes.into_iter().filter_map(|outcome| match outcome {
                    AgentSessionRecentThread::Importable { source, .. } => Some(source),
                    _ => None,
                });
                completed = sources.collect();
            }
            "again" => {
                let outcomes = recent(&host, workspace_root, completed.clone()).await;
                assert_eq!(
                    told(&outcomes, &host.root),
                    case["outcomes"],
                    "{workspace_root}"
                );
            }
            other => unreachable!("{other}"),
        }
    }
    assert_eq!(replayed, 11);
}

#[tokio::test(flavor = "multi_thread")]
async fn finds_nothing_while_import_is_off() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let host = host(&cases).await;
    let settings = &host.fixture.settings;
    settings.update(json!({ "enableAgentHistoryImport": false }));
    assert_eq!(
        host.scanner.scan().await.unwrap(),
        Some(json!({ "candidates": [], "scannedAt": "2026-08-22T12:00:00.000Z" }))
    );
    assert_eq!(recent(&host, "~/repos/app", Vec::new()).await, []);
}

/// Node sends a saved secret as empty, so where such a home is only Node knows.
#[tokio::test(flavor = "multi_thread")]
async fn leaves_a_home_that_is_saved_as_a_secret_to_node() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let host = host(&cases).await;
    assert!(host.scanner.finds_every_home().await.unwrap());
    assert!(host.scanner.scan().await.unwrap().is_some());

    let secret = json!({ "name": "CLAUDE_CONFIG_DIR", "value": "", "sensitive": true });
    host.fixture.settings.update(json!({ "providerInstances": {
        "claudeAgent": {
            "driver": "claudeAgent", "enabled": true, "environment": [secret], "config": {},
        },
    } }));
    assert!(!host.scanner.finds_every_home().await.unwrap());
    assert_eq!(host.scanner.scan().await.unwrap(), None);
    assert!(lock(&host.scanner.0.cached).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn finds_a_home_that_is_saved_as_a_secret_without_node() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let host = host(&cases).await;
    let settings = &host.fixture.settings;
    let mut instances = settings.get_settings().await.unwrap()["providerInstances"].take();
    // The recording has one home twice. Only the instance that names it in a variable stays.
    instances.as_object_mut().unwrap().remove("claudeAgent");
    let variable = &mut instances["claude_copy"]["environment"][0];
    variable["sensitive"] = json!(true);
    variable["valueRedacted"] = json!(true);
    let settings_in_force = json!({ "providerInstances": instances });
    settings.update(with_plain_homes(&settings_in_force));

    assert!(host.scanner.finds_every_home().await.unwrap());
    let answer = host.scanner.scan().await.unwrap().unwrap();
    let recorded = recorded().find(|case| case["name"] == "scan").unwrap();
    assert_eq!(redact(answer, &host.root), recorded["answer"]);
}

/// A transcript that changed after the scan is read as it is now, and one that is gone is skipped.
#[tokio::test(flavor = "multi_thread")]
async fn reads_a_transcript_as_it_is_at_the_import() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let host = host(&cases).await;
    host.scanner.scan().await.unwrap();
    let before = recent(&host, "~/repos/other", Vec::new()).await;
    let [AgentSessionRecentThread::Importable { source, .. }] = before.as_slice() else {
        panic!("{before:?}");
    };
    let line = json!({
        "type": "assistant",
        "message": { "role": "assistant", "content": [{ "type": "text", "text": "More." }] },
    });
    let contents = fs::read_to_string(&source.file_path).unwrap();
    fs::write(&source.file_path, format!("{contents}{line}\n")).unwrap();
    let after = recent(&host, "~/repos/other", vec![source.clone()]).await;
    let [AgentSessionRecentThread::Importable { thread, .. }] = after.as_slice() else {
        panic!("{after:?}");
    };
    assert_eq!(thread.messages.last().unwrap().text, "More.");

    fs::remove_file(&source.file_path).unwrap();
    assert_eq!(
        recent(&host, "~/repos/other", Vec::new()).await,
        [AgentSessionRecentThread::Skipped]
    );
}
