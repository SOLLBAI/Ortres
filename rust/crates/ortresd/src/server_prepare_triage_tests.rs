#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;

use ortres_protocol::{Router, Session};
use pretty_assertions::assert_eq;

use super::*;
use crate::git_execute::GitResult;
use crate::methods::is_local;
use crate::triage_prompt::TRIAGE_PLAYBOOK;

const GOLDEN: &str = include_str!("../../../fixtures/golden/server.prepareTriage/node.ndjson");
const VERSION: &str = "1.1.0";
const PID: u32 = 4242;

fn takes(payload: Value) -> bool {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    is_local(
        &json!({ "_tag": "Request", "id": "1", "tag": "server.prepareTriage", "payload": payload, "headers": [] }),
        &session,
    )
}

/// The commit in the recorded context: `(main, commit <commit>)`.
fn commit_of(context: &str) -> String {
    let (_, rest) = context.split_once(", commit ").unwrap();
    rest.split(')').next().unwrap().to_owned()
}

/// Git over a source repository whose `main`, and maybe release tag, is `commit`.
fn git_over(commit: &str, tagged: bool) -> GitExecuteFn {
    let commit = commit.to_owned();
    Arc::new(move |input: ExecuteGitInput| {
        let stdout = match input.args[0].as_str() {
            "ls-remote" if tagged => {
                format!("{commit}\trefs/heads/main\n{commit}\trefs/tags/v{VERSION}\n")
            }
            "ls-remote" => format!("{commit}\trefs/heads/main\n"),
            "rev-parse" => format!("{commit}\n"),
            "init" | "remote" | "fetch" | "checkout" => {
                return std::future::pending().boxed();
            }
            other => panic!("unexpected git {other}"),
        };
        let result = GitResult {
            exit_code: Some(0),
            stdout,
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        std::future::ready(Ok(result)).boxed()
    })
}

async fn triage_in(base: &Path, execute_git: GitExecuteFn) -> TriageService {
    let path = |parts: &[&str]| {
        let mut path = base.to_path_buf();
        path.extend(parts);
        path.to_string_lossy().into_owned()
    };
    let config = ServerConfig {
        base_dir: path(&[]),
        paths: ServerDerivedPaths {
            state_dir: path(&["userdata"]),
            db_path: path(&["userdata", "statev2.sqlite"]),
            settings_path: path(&["userdata", "settings.json"]),
            logs_dir: path(&["userdata", "logs"]),
            server_log_path: None,
            provider_event_log_path: path(&["userdata", "logs", "provider", "events.log"]),
            terminal_logs_dir: path(&["userdata", "logs", "terminals"]),
            provider_status_cache_dir: path(&["caches"]),
            secrets_dir: path(&["userdata", "secrets"]),
        },
    };
    let services = TriageServiceHost {
        execute_git,
        server_version: VERSION.to_owned(),
        node_version: "v24.0.0".to_owned(),
        pid: PID,
    };
    triage_service::layer(config, services).await
}

/// `text` as the recording redacts it; `session` is the folder's name, made from the time.
fn redacted(text: &str, base: &Path, session: &str) -> String {
    let (date, clock) = session.split_once('T').unwrap();
    let clock = clock.replacen('-', ":", 2).replacen('-', ".", 1);
    let text = text
        .replace("%5C", "\\")
        .replace(&*base.to_string_lossy(), "<base>")
        .replace('\\', "/")
        .replace(session, "<time>")
        .replace(&format!("{date}T{clock}"), "<time>")
        .replace(&format!("(pid {PID},"), "(pid <pid>,");
    let lines = text.split('\n').map(|line| {
        if line.starts_with("- OS: ") {
            "- OS: <os>"
        } else if line.starts_with("- Node: ") {
            "- Node: <node>"
        } else {
            line
        }
    });
    lines.collect::<Vec<_>>().join("\n")
}

#[tokio::test]
async fn answers_and_writes_like_node_in_the_recorded_cases() {
    let mut names = Vec::new();
    for line in GOLDEN.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let name = case["name"].as_str().unwrap().to_owned();
        let context = case["context"].as_str().unwrap();
        let commit = commit_of(context);
        let root = tempfile::tempdir().unwrap();
        let base = root.path();
        if name.ends_with(".cloned") {
            std::fs::create_dir_all(base.join("source").join(&commit).join(".git")).unwrap();
        }
        let git = git_over(&commit, name.starts_with("triage.release"));
        let triage = triage_in(base, git).await;

        assert!(takes(case["payload"].clone()), "{name}");
        let input = read_input(&case["payload"]).unwrap();
        let answer = prepare(&triage, &input, false).await.unwrap();

        let sessions = base.join("userdata").join("triage");
        let session = std::fs::read_dir(sessions)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let folder = session.file_name().to_string_lossy().into_owned();
        let prompt = redacted(answer["prompt"].as_str().unwrap(), base, &folder);
        assert_eq!(
            json!({ "ok": { "prompt": prompt } }),
            case["exit"],
            "{name}"
        );
        assert_eq!(answer.as_object().unwrap().len(), 1, "{name}");
        let written = std::fs::read_to_string(session.path().join("context.md")).unwrap();
        assert_eq!(redacted(&written, base, &folder), context, "{name}");
        let playbook = std::fs::read_to_string(session.path().join("triage-playbook.md")).unwrap();
        let header = playbook.strip_suffix(TRIAGE_PLAYBOOK).unwrap();
        assert_eq!(redacted(header, base, &folder), case["playbook"], "{name}");
        names.push(name);
    }
    assert_eq!(names.len(), 3);
}

#[tokio::test]
async fn names_the_server_log_only_without_node() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().to_owned();
    let host = crate::texts_without_node::triage_host(&base, VERSION);
    let log = host["serverLogPath"].as_str().unwrap().to_owned();
    let node = Arc::new(NodeCalls::default());
    node.answer_here(Box::new(move |tag, _| {
        (tag == HOST).then(|| std::future::ready(Ok(host.clone())).boxed())
    }));

    let triage = make(&node, "no-such-git").await.unwrap();
    let input = read_input(&json!({ "client": {} })).unwrap();
    prepare(&triage, &input, true).await.unwrap();

    let sessions = std::fs::read_dir(base.join("userdata").join("triage")).unwrap();
    let session = sessions.last().unwrap().unwrap().path();
    let context = std::fs::read_to_string(session.join("context.md")).unwrap();
    let line =
        format!("\n- Server log (ndjson, with one rotated copy `.1`): {log}\n- Service log ");
    assert!(context.contains(&line), "{context}");
    assert!(!GOLDEN.contains("Server log"));
}

#[test]
fn leaves_clients_node_would_refuse_or_change_to_node() {
    assert!(takes(json!({ "client": {} })));
    assert!(takes(
        json!({ "client": { "os": "Linux", "osMajorVersion": 6 } })
    ));
    for client in [
        json!({ "label": "" }),
        json!({ "label": " Phone" }),
        json!({ "browser": null }),
        json!({ "appVersion": 1 }),
        json!({ "osMajorVersion": 1.5 }),
        json!({ "osMajorVersion": "19" }),
        json!({ "deviceType": "toaster" }),
        json!({ "surface": "tv" }),
        json!({ "webDeployment": "elsewhere" }),
        json!([]),
        json!(null),
    ] {
        assert!(!takes(json!({ "client": client })), "{client}");
    }
    for payload in [json!({}), json!([]), json!(null)] {
        assert!(!takes(payload.clone()), "{payload}");
    }
}

#[tokio::test]
async fn hands_back_without_git_or_an_answer_from_node() {
    let node = Arc::<NodeCalls>::default();
    let payload = json!({ "client": {} });
    let deferred = |reason: &str| {
        Err(Failure::Die(
            json!({ "_tag": "OrtresdDefer", "reason": reason }),
        ))
    };
    let no_git = handler(&node, None, &payload).await;
    assert_eq!(no_git, deferred(HandBack::NoGit.code()));
    let not_connected = handler(&node, Some("git"), &payload).await;
    assert_eq!(not_connected, deferred(HandBack::NodeCall.code()));
}

#[tokio::test]
async fn hands_back_when_the_session_cannot_be_written() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("userdata"), "a file").unwrap();
    let triage = triage_in(root.path(), git_over("abc", false)).await;
    let input = read_input(&json!({ "client": {} })).unwrap();
    let Err(Failure::Die(defect)) = prepare(&triage, &input, false).await else {
        panic!("expected a hand-back");
    };
    assert_eq!(defect["_tag"], "OrtresdDefer");

    let Err(Failure::Fail(error)) = prepare(&triage, &input, true).await else {
        panic!("expected the error of the contract");
    };
    assert_eq!(error["_tag"], "ServerPrepareTriageError");
    let folder = root.path().join("userdata").join("triage");
    let cause = error["cause"].as_str().unwrap();
    assert!(cause.starts_with(folder.to_str().unwrap()), "{cause}");
}
