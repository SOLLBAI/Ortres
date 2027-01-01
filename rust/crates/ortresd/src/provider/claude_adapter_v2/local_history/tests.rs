use std::path::PathBuf;
use std::sync::Arc;

use pretty_assertions::assert_eq;
use serde_json::json;

use super::super::lock;
use super::super::test_harness::*;
use super::managed::{Machine, read_files};
use super::settings::Settings;
use super::*;
use crate::provider::claude_code_model_routes::{
    ClaudeModelSettingsReadError, ReportedModel, ResolveSettingsOptions, SettingsKey,
    make_claude_code_model_routes, resolve_claude_model_settings_key,
};

const NODE: &str = include_str!("../../../../../../fixtures/golden/claude_history/node.json");

fn write(path: PathBuf, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn golden() -> Value {
    serde_json::from_str(NODE).unwrap()
}

fn settings(value: Value) -> Settings {
    serde_json::from_value(value).unwrap()
}

#[test]
fn resolves_the_settings_that_node_resolves() {
    for case in golden()["settings"].as_array().unwrap() {
        let home = tempfile::tempdir().unwrap();
        for (name, contents) in case["files"].as_object().unwrap() {
            let text = contents.as_str().map(str::to_owned);
            write(
                home.path().join(name),
                &text.unwrap_or_else(|| contents.to_string()),
            );
        }
        let mut options = json!({
            "cwd": home.path().join("repo"),
            "settingSources": ["user", "project", "local"],
        });
        merge(&mut options, case["options"].clone());
        let config = home.path().join("config");
        let resolved = settings::resolve(&config, &options, Machine::default()).unwrap();
        assert_eq!(resolved["effective"], case["effective"], "{case}");
        assert_eq!(resolved["sources"], case["sources"], "{case}");
    }
}

#[test]
fn reads_the_messages_that_node_reads() {
    let golden = golden();
    let session = golden["session"].as_str().unwrap();
    for case in golden["sessions"].as_array().unwrap() {
        let home = tempfile::tempdir().unwrap();
        let lines = case["lines"].as_array().unwrap().iter();
        let lines: Vec<&str> = lines.map(|line| line.as_str().unwrap()).collect();
        let file = home.path().join(format!("projects/-repo/{session}.jsonl"));
        write(file, &lines.join("\n"));
        let messages = sessions::messages(home.path(), session, Some("/repo")).unwrap();
        assert_eq!(json!(messages), case["messages"], "{}", case["name"]);
    }
    for case in golden["lookups"].as_array().unwrap() {
        let home = tempfile::tempdir().unwrap();
        let folder = home
            .path()
            .join("projects")
            .join(case["folder"].as_str().unwrap());
        let line = json!({ "type": "user", "uuid": "a", "parentUuid": null, "message": {} });
        write(folder.join(format!("{session}.jsonl")), &line.to_string());
        let asked = case["sessionId"].as_str().unwrap();
        let dir = case["options"]["dir"].as_str();
        let messages = sessions::messages(home.path(), asked, dir).unwrap();
        assert_eq!(json!(messages.len() == 1), case["found"], "{case}");
        if let Some(dir) = dir {
            assert_eq!(json!(sessions::project_folder(dir)), case["folder"]);
        }
    }
    let empty = tempfile::tempdir().unwrap();
    let missing = sessions::messages(empty.path(), session, Some("/repo")).unwrap();
    assert_eq!(json!(missing), golden["missing"]);
}

/// `settled` of the recorder.
fn settled(copy: &str, source: &str, session_id: &str) -> String {
    let mut named = copy.replace(session_id, "<session>");
    for line in copy.lines() {
        let line: Value = serde_json::from_str(line).unwrap_or_default();
        let Some(id) = line["uuid"].as_str() else {
            continue;
        };
        let name = match line["forkedFrom"]["messageUuid"].as_str() {
            Some(from) => format!("<copy of {}>", &from[from.len() - 2..]),
            None => "<new>".to_owned(),
        };
        named = named.replace(id, &name);
        let time = line["timestamp"].as_str();
        if let Some(time) = time.filter(|time| !source.contains(time)) {
            named = named.replace(time, "<now>");
        }
    }
    named
}

#[test]
fn copies_a_session_as_node_does() {
    let golden = golden();
    let session = golden["session"].as_str().unwrap();
    let now = "2027-01-01T00:00:00.000Z";
    for case in golden["forks"].as_array().unwrap() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("projects/-repo");
        let source = case["source"].as_str().unwrap();
        write(folder.join(format!("{session}.jsonl")), source);
        let forked = match fork::fork(home.path(), session, &case["options"], now) {
            Ok(forked) => forked,
            Err(error) => {
                assert_eq!(json!(error), case["error"], "{}", case["name"]);
                assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
                continue;
            }
        };
        let id = forked["sessionId"].as_str().unwrap();
        let copy = std::fs::read_to_string(folder.join(format!("{id}.jsonl"))).unwrap();
        // Half an emoji is an escape that this parser refuses, so its line keeps its ids.
        if copy.contains("\\ud83d") {
            assert!(
                copy.contains(r#"{"a":"cut \ud83d","n":1,"m":1e+21}"#),
                "{copy}"
            );
            continue;
        }
        let answer = settled(&format!("{copy}{forked}"), source, id);
        let mut lines: Vec<&str> = answer.split('\n').collect();
        assert_eq!(json!(lines.pop()), case["answer"], "{}", case["name"]);
        lines.push("");
        assert_eq!(json!(lines), case["copy"], "{}", case["name"]);
        let kept = std::fs::read_to_string(folder.join(format!("{session}.jsonl"))).unwrap();
        assert_eq!(kept, source);
    }
}

#[test]
fn refuses_to_copy_what_is_no_session() {
    let home = tempfile::tempdir().unwrap();
    let error = fork::fork(home.path(), "../x", &json!({}), "now").unwrap_err();
    assert_eq!(error, "Invalid sessionId: ../x");
}

#[test]
fn reads_what_a_subagent_said_as_node_does() {
    let golden = golden();
    let session = golden["session"].as_str().unwrap();
    for case in golden["subagents"].as_array().unwrap() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config");
        write(config.join(format!("projects/-repo/{session}.jsonl")), "{}");
        for (name, contents) in case["files"].as_object().unwrap() {
            let text = contents.as_str().map(str::to_owned);
            let text = text.unwrap_or_else(|| contents.to_string());
            write(home.path().join(name), &text);
        }
        let messages = subagents::messages(&config, session, &case["options"]).unwrap();
        assert_eq!(json!(messages), case["messages"], "{}", case["name"]);
    }
}

/// Claude Code names its models once, in the folder of the server. A project with settings of its
/// own for them does not take these names over.
#[tokio::test]
async fn the_names_of_models_follow_the_settings_of_a_project() {
    let home = tempfile::tempdir().unwrap();
    let folder = |name: &str| {
        let folder = home.path().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        folder.to_string_lossy().into_owned()
    };
    let (config, server, plain, own) = (
        folder("config"),
        folder("server"),
        folder("plain"),
        folder("own"),
    );
    let settings_of = |folder: &str| Path::new(folder).join(".claude/settings.json");
    write(
        settings_of(&plain),
        r#"{ "permissions": { "allow": ["Read"] } }"#,
    );
    write(
        settings_of(&own),
        r#"{ "modelOverrides": { "sonnet": "company" } }"#,
    );
    let key: SettingsKey = Arc::new(move |cwd| {
        let config = config.clone();
        async move {
            let resolve = |asked: ResolveSettingsOptions| {
                let options = json!({ "cwd": asked.cwd, "settingSources": asked.setting_sources });
                let resolved = settings::resolve(Path::new(&config), &options, Machine::default());
                let resolved = resolved.map(|resolved| serde_json::from_value(resolved).unwrap());
                std::future::ready(resolved.map_err(|cause| ClaudeModelSettingsReadError { cause }))
            };
            let sources = ["user", "project", "local"].map(str::to_owned);
            resolve_claude_model_settings_key(resolve, &sources, cwd.as_deref()).await
        }
        .boxed()
    });
    let routes = make_claude_code_model_routes(key, server);
    let model = json!({ "value": "sonnet", "resolvedModel": "claude-sonnet" });
    let models: Vec<ReportedModel> = vec![serde_json::from_value(model).unwrap()];
    routes.record(models.clone()).await;
    routes.settle();
    assert_eq!(routes.reported_for(Some(plain)).await, models);
    assert!(routes.reported_for(Some(own)).await.is_empty());
}

#[test]
fn reads_text_that_was_cut_inside_an_emoji() {
    let session = "aaaaaaaa-0000-4000-8000-000000000000";
    let home = tempfile::tempdir().unwrap();
    let line = r#"{"type":"user","uuid":"a","parentUuid":null,"message":{"content":"cut \ud83d"}}"#;
    let file = home.path().join(format!("projects/-repo/{session}.jsonl"));
    write(file, line);
    let messages = sessions::messages(home.path(), session, None).unwrap();
    assert_eq!(messages[0]["message"]["content"], "cut \u{FFFD}");
}

#[test]
fn puts_the_parts_of_a_managed_file_together() {
    let home = tempfile::tempdir().unwrap();
    let read = || read_files(home.path());
    assert_eq!(read().unwrap(), None);
    let part = |name: &str, contents: &str| write(home.path().join(name), contents);
    part("managed-settings.json", "");
    assert_eq!(read().unwrap(), Some(Settings::new()));
    part(
        "managed-settings.json",
        r#"{ "model": "a", "permissions": { "deny": ["Read"] }, "fallbackModel": ["a"] }"#,
    );
    part(
        "managed-settings.d/20-b.json",
        r#"{ "model": "c", "fallbackModel": ["c"] }"#,
    );
    part(
        "managed-settings.d/10-a.json",
        r#"{ "model": "b", "permissions": { "deny": ["Read", "Bash"] } }"#,
    );
    part("managed-settings.d/.hidden.json", "{broken");
    part("managed-settings.d/notes.txt", "{broken");
    assert_eq!(
        read().unwrap(),
        Some(settings(json!({
            "model": "c",
            "permissions": { "deny": ["Read", "Bash"] },
            "fallbackModel": ["c"],
        })))
    );
    part("managed-settings.d/30-c.json", "[]");
    assert!(read().is_err());
}

#[test]
fn the_highest_managed_source_applies() {
    let machine = |device: Value, files: Value, user: Value| {
        let some = |value: Value| (!value.is_null()).then(|| settings(value));
        Machine {
            device: some(device),
            files: some(files),
            user: some(user),
        }
    };
    let named = |name: &str| json!({ "model": name });
    let policy = |machine: Machine, remote: Value| {
        let policy = machine.policy(remote.as_object().cloned());
        policy.map_or(Value::Null, Value::Object)
    };
    let all = || machine(named("device"), named("files"), named("user"));
    assert_eq!(policy(all(), named("remote")), named("remote"));
    assert_eq!(policy(all(), json!({})), named("device"));
    // Neither says anything of its own.
    let empty = json!({ "managedSourcesBehavior": "first-wins", "model": null });
    let files = machine(empty.clone(), named("files"), named("user"));
    assert_eq!(policy(files, Value::Null), named("files"));
    let user = machine(empty, Value::Null, named("user"));
    assert_eq!(policy(user, Value::Null), named("user"));
    // The user's own source stays out once an administrator said anything, readable or not.
    let unreadable = machine(json!({ "model": 4 }), Value::Null, named("user"));
    assert_eq!(policy(unreadable, Value::Null), Value::Null);
    let variables = machine(
        json!({ "env": { "A": "device" } }),
        json!({ "env": { "A": "files", "B": "files" }, "model": "files" }),
        json!({ "env": { "C": "user" } }),
    );
    assert_eq!(
        policy(variables, Value::Null),
        json!({ "env": { "A": "device", "B": "files" } })
    );
    let combined = json!({ "managedSourcesBehavior": "merge" });
    let combined = machine(combined, named("files"), Value::Null);
    assert_eq!(policy(combined, Value::Null), named("files"));
}

/// Nothing here was seen in a run of the provider's program. These rest only on the description
/// of `managedSourcesBehavior` in `sdk.d.ts`: that only the highest source can ask, the order of
/// the sources, and every key of `HIGHEST_ONLY` and `WHOLE` with `managedMcpServers`, `env` and the
/// restrictions `disable*` and `allowManaged*Only`. Of these the test has `modelPicker`,
/// `apiKeyHelper`, `permissions.defaultMode`, `availableModels`, `modelOverrides`,
/// `managedMcpServers`, `env`, `disableAutoMode` and `permissions.disableBypassPermissionsMode`.
/// `permissions.blockReadsOutsideWorkingDirectories` rests on its own description there.
/// `policyHelpers` is not named there at all: it is a guess from "the policyHelper configuration".
/// The "sandbox lock family" has no list there, so its keys are combined like any other value.
#[test]
fn managed_sources_combine_where_the_highest_says_so() {
    let combined = |device: Value, files: Value| {
        let mut remote = device;
        remote["managedSourcesBehavior"] = "merge".into();
        let machine = Machine {
            files: Some(settings(files)),
            user: Some(settings(json!({ "language": "user" }))),
            ..Machine::default()
        };
        Value::Object(machine.policy(remote.as_object().cloned()).unwrap())
    };
    let policy = combined(
        json!({
            "model": "high",
            "permissions": {
                "deny": ["Read"],
                "blockReadsOutsideWorkingDirectories": false,
            },
            "availableModels": ["a"],
            "env": { "A": "high" },
            "managedMcpServers": { "one": { "url": "high" } },
        }),
        json!({
            "model": "low",
            "language": "low",
            "modelPicker": { "replaceBuiltInOptions": true },
            "apiKeyHelper": "low",
            "permissions": {
                "deny": ["Bash", "Read"],
                "ask": ["Edit"],
                "defaultMode": "plan",
                "disableBypassPermissionsMode": "disable",
                "blockReadsOutsideWorkingDirectories": true,
            },
            "disableAutoMode": "disable",
            "availableModels": ["b"],
            "modelOverrides": { "a": "b" },
            "env": { "A": "low", "B": "low" },
            "managedMcpServers": { "one": { "url": "low", "x": 1 }, "two": {} },
        }),
    );
    assert_eq!(
        policy,
        json!({
            "model": "high",
            "language": "low",
            "permissions": {
                "deny": ["Read", "Bash"],
                "ask": ["Edit"],
                "disableBypassPermissionsMode": "disable",
                "blockReadsOutsideWorkingDirectories": true,
            },
            "disableAutoMode": "disable",
            "availableModels": ["a"],
            "env": { "A": "high", "B": "low" },
            "managedMcpServers": { "one": { "url": "high" }, "two": {} },
        })
    );
    // The names of the models are those of the source that lists them, or of one above it.
    let models = json!({ "availableModels": ["b"], "modelOverrides": { "b": "c" } });
    assert_eq!(
        combined(json!({ "language": "high" }), models.clone())["modelOverrides"],
        json!({ "b": "c" })
    );
    let named = json!({ "modelOverrides": { "b": "d" } });
    assert_eq!(
        combined(named, models)["modelOverrides"],
        json!({ "b": "d" })
    );
    // Only the highest source can ask for it.
    let machine = Machine {
        device: Some(settings(json!({ "model": "device" }))),
        files: Some(settings(
            json!({ "managedSourcesBehavior": "merge", "language": "low" }),
        )),
        ..Machine::default()
    };
    assert_eq!(
        machine.policy(None),
        Some(settings(json!({ "model": "device" })))
    );
}

const SAVED: &str = "aaaaaaaa-0000-4000-8000-000000000000";

/// A server over the Claude folder in `home`, and its session of the saved thread.
async fn server(home: &Path) -> Harness {
    let config = home.to_owned();
    let mut harness = Harness::with(Options {
        environment: claude_home(home),
        history: Some(Arc::new(LocalHistory)),
        resolve: Arc::new(move |asked| {
            let options = json!({
                "cwd": asked.cwd,
                "settingSources": asked.setting_sources,
                "serverManagedSettings": asked.server_managed_settings,
            });
            let resolved = settings::resolve(&config, &options, Machine::default());
            resolved.map(|resolved| resolved["effective"].clone())
        }),
        ..Options::default()
    })
    .await;
    resume_thread(&mut harness).await;
    harness
}

async fn resume_thread(harness: &mut Harness) {
    let saved = json!({ "nativeThreadRef": { "nativeId": SAVED } });
    let thread = with(harness.thread.clone(), saved);
    let resumed = harness
        .session
        .resume_thread(decode(json!({ "providerThread": thread })));
    harness.thread = resumed.await.unwrap();
}

/// Ends the running turn in the saved session.
async fn finish(harness: &Harness, uuid: &str) {
    let result = with(result_frame(uuid, "Done."), json!({ "session_id": SAVED }));
    harness.offer(result).await;
    let last = harness.terminals().pop().unwrap();
    assert_eq!(last["status"], "completed");
}

fn save_interrupted_session(home: &Path) {
    let interrupted = [json!({ "type": "text", "text": "[Request interrupted by user]" })];
    let lines = [
        json!({
            "type": "user", "uuid": "prompt", "parentUuid": null,
            "message": { "role": "user", "content": "Hi" },
        }),
        json!({
            "type": "assistant", "uuid": "reply", "parentUuid": "prompt",
            "message": { "role": "assistant", "id": "a", "model": "m", "content": [] },
        }),
        json!({
            "type": "user", "uuid": "stop", "parentUuid": "reply",
            "message": { "role": "user", "content": interrupted },
        }),
    ];
    let lines = lines.map(|line| format!("{line}\n")).concat();
    write(
        home.join(format!("projects/-workspace/{SAVED}.jsonl")),
        &lines,
    );
}

#[tokio::test(start_paused = true)]
async fn a_thread_goes_on_after_a_turn_an_idle_stop_and_a_restart() {
    let home = tempfile::tempdir().unwrap();
    save_interrupted_session(home.path());
    let mut harness = server(home.path()).await;
    harness.start(harness.turn("one", 1, "One")).await.unwrap();
    assert_eq!(harness.options()["resume"], SAVED);
    assert_eq!(harness.options()["permissionMode"], "bypassPermissions");
    finish(&harness, "result-1").await;
    harness.start(harness.turn("two", 2, "Two")).await.unwrap();
    assert_eq!(harness.processes(), 1);
    finish(&harness, "result-2").await;

    harness.session = open_session(&harness.adapter, &harness.seen, "after-idle")
        .await
        .0;
    resume_thread(&mut harness).await;
    let next = harness.turn("three", 3, "Three");
    harness.start(next.clone()).await.unwrap();
    assert_eq!(harness.processes(), 2);
    assert_eq!(harness.options()["resume"], SAVED);

    // The server ends while the third turn runs, and the next one takes the turn up again.
    let restarted = server(home.path()).await;
    let mut interrupted = with(next, json!({ "providerThread": restarted.thread }));
    let message = interrupted.as_object_mut().unwrap().remove("message");
    interrupted["messageId"] = message.unwrap()["messageId"].clone();
    let resumed = restarted.session.resume_turn(decode(interrupted)).unwrap();
    resumed.await.unwrap();
    restarted.settle().await;
    assert_eq!(restarted.options()["resume"], SAVED);
    let arguments = lock(&restarted.seen).arguments.last().unwrap().join(" ");
    // Only the history says that the stop in it has to be left out.
    assert!(
        arguments.contains("--resume-session-at=reply"),
        "{arguments}"
    );
    finish(&restarted, "result-3").await;
}

#[tokio::test(start_paused = true)]
async fn a_setting_keeps_bypass_off() {
    let home = tempfile::tempdir().unwrap();
    let forbidden = r#"{ "permissions": { "disableBypassPermissionsMode": "disable" } }"#;
    write(home.path().join("settings.json"), forbidden);
    let harness = server(home.path()).await;
    harness.start(harness.turn("one", 1, "One")).await.unwrap();
    assert_eq!(harness.options()["permissionMode"], "auto");
}

#[test]
fn reads_only_the_tail_that_resumption_needs() {
    use ortres_provider::claude_query_runner::claude_resume_history;

    let golden = golden();
    let session = golden["session"].as_str().unwrap();
    for case in golden["sessions"].as_array().unwrap() {
        let home = tempfile::tempdir().unwrap();
        let lines = case["lines"].as_array().unwrap().iter();
        let lines: Vec<&str> = lines.map(|line| line.as_str().unwrap()).collect();
        let file = home.path().join(format!("projects/-repo/{session}.jsonl"));
        write(file, &lines.join("\n"));
        let full = sessions::messages(home.path(), session, Some("/repo")).unwrap();
        let mut cuts = vec![None, Some("not-a-uuid")];
        cuts.extend(
            full.iter()
                .map(|message| message["uuid"].as_str())
                .filter(Option::is_some),
        );
        for at in cuts {
            let at_owned = at.map(str::to_owned);
            let tail =
                sessions::resume_messages(home.path(), session, Some("/repo"), at_owned.as_deref())
                    .unwrap();
            assert_eq!(
                claude_resume_history(&tail, at),
                claude_resume_history(&full, at),
                "{} at {at:?}",
                case["name"]
            );
        }
    }
}

fn write_generated_transcript(
    path: &Path,
    count: u32,
    payload_bytes: usize,
) -> (usize, String, String) {
    use std::io::Write as _;

    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut writer = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let payload = "x".repeat(payload_bytes);
    let uuid = |index: u32| format!("{index:08}-0000-4000-8000-000000000000");
    let mut previous: Option<String> = None;
    let mut last_assistant = String::new();
    for index in 0..count {
        let id = uuid(index);
        let (kind, content) = if index % 2 == 0 {
            ("user", json!(format!("{payload} {index}")))
        } else {
            (
                "assistant",
                json!([{ "type": "text", "text": format!("{payload} {index}") }]),
            )
        };
        let line = json!({
            "type": kind,
            "uuid": id,
            "parentUuid": previous.as_deref(),
            "sessionId": "bbbbbbbb-0000-4000-8000-000000000000",
            "isSidechain": false,
            "timestamp": "2026-10-01T00:00:00.000Z",
            "message": { "role": kind, "id": format!("msg_{index}"), "content": content },
        });
        writeln!(writer, "{line}").unwrap();
        if kind == "assistant" {
            last_assistant = id.clone();
        }
        previous = Some(id);
        if index % 16 == 0 {
            let progress = json!({
                "type": "progress",
                "uuid": format!("ffffffff-{index:08}-4000-8000-000000000000"),
                "parentUuid": previous.as_deref(),
                "isSidechain": false,
                "data": payload.as_str(),
            });
            writeln!(writer, "{progress}").unwrap();
        }
    }
    let abort = uuid(count + 1);
    let abort_line = json!({
        "type": "user",
        "uuid": abort,
        "parentUuid": previous.as_deref(),
        "sessionId": "bbbbbbbb-0000-4000-8000-000000000000",
        "isSidechain": false,
        "message": { "role": "user", "content": [{ "type": "text", "text": "[Request interrupted by user]" }] },
    });
    writeln!(writer, "{abort_line}").unwrap();
    writer.flush().unwrap();
    let bytes = std::fs::metadata(path).unwrap().len() as usize;
    (bytes, last_assistant, abort)
}

#[test]
fn resumes_a_large_generated_transcript_from_its_tail() {
    use ortres_provider::claude_query_runner::claude_resume_history;

    let session = "bbbbbbbb-0000-4000-8000-000000000000";
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(format!("projects/-repo/{session}.jsonl"));
    let (bytes, last_assistant, abort) = write_generated_transcript(&file, 4_000, 4_096);
    assert!(bytes > 16 * 1024 * 1024, "{bytes} bytes");
    let tail = sessions::resume_messages(home.path(), session, Some("/repo"), None).unwrap();
    assert_eq!(tail.len(), 2);
    assert_eq!(tail[0]["uuid"].as_str(), Some(last_assistant.as_str()));
    assert_eq!(tail[1]["uuid"].as_str(), Some(abort.as_str()));
    let tail_bytes = serde_json::to_vec(&tail).unwrap().len();
    assert!(tail_bytes < bytes / 100, "{tail_bytes} of {bytes}");
    assert_eq!(
        claude_resume_history(&tail, None)
            .resume_session_at
            .as_deref(),
        Some(last_assistant.as_str())
    );
}

#[test]
#[ignore = "benchmark: generates a 200 MB transcript"]
fn benchmark_resuming_a_200_mb_transcript() {
    let session = "bbbbbbbb-0000-4000-8000-000000000000";
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(format!("projects/-repo/{session}.jsonl"));
    let (bytes, ..) = write_generated_transcript(&file, 49_000, 4_096);
    assert!(bytes > 200 * 1024 * 1024, "{bytes} bytes");
    let started = std::time::Instant::now();
    let tail = sessions::resume_messages(home.path(), session, Some("/repo"), None).unwrap();
    let elapsed = started.elapsed();
    assert_eq!(tail.len(), 2);
    eprintln!("resumed {bytes} bytes in {elapsed:?}");
}
