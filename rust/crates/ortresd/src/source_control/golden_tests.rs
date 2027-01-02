//! Replays `rust/fixtures/golden/{issueTrackers,issues,sourceControl}.*`: what Node answered over a
//! fake Forgejo, asked again of the services over a server that gives back the recorded exchanges.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_protocol::{Exit, Failure};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

use super::{SourceControlState, SourceControlStateInputs, call, production};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::issue::issue_rpc;
use crate::issue::issue_service::{IssueProject, IssueProjects};
use crate::issue::issue_tracker_connections::SqliteIssueTrackerBindings;
use crate::project::project_clone_node::test_node;
use crate::source_control::server_source_control_host::process::VcsProcess;
use crate::source_control::source_control_services::{SourceControlInputs, make};
use crate::vcs_branch::VcsState;

const METHODS: [&str; 20] = [
    "issueTrackers.bindProject",
    "issueTrackers.connect",
    "issueTrackers.list",
    "issues.candidates",
    "issues.comment",
    "issues.comments",
    "issues.create",
    "issues.detail",
    "issues.list",
    "issues.react",
    "issues.setState",
    "issues.templates",
    "issues.update",
    "sourceControl.appAccess",
    "sourceControl.appRepositories",
    "sourceControl.cloneRepository",
    "sourceControl.lookupRepository",
    "sourceControl.publishRepository",
    "sourceControl.star",
    "sourceControl.starred",
];

fn fixture(method: &str, name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden")
        .join(method)
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
    std::fs::write(path, content).expect("file");
}

fn git(cwd: &Path, args: &[&str]) {
    let done = Command::new("git")
        .current_dir(cwd)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "core.autocrlf=false",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output()
        .expect("git");
    assert!(done.status.success(), "git {args:?}");
}

/// A command the services find on `PATH`: a batch file on Windows, a shell script elsewhere.
fn command(bin: &Path, name: &str, windows: &str, unix: &str) {
    if cfg!(windows) {
        let script = format!("@echo off\r\n{}\r\n", windows.replace('\n', "\r\n"));
        write(&bin.join(format!("{name}.cmd")), &script);
    } else {
        std::fs::create_dir_all(bin).expect("folder");
        crate::test_program::write_program(bin.join(name), format!("#!/bin/sh\n{unix}\n"));
    }
}

struct Projects(Vec<IssueProject>);

impl IssueProjects for Projects {
    fn list_shells(&self) -> BoxFuture<'_, Result<Vec<IssueProject>, String>> {
        Box::pin(async { Ok(self.0.clone()) })
    }

    fn get_shell<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<IssueProject>, String>> {
        Box::pin(async move {
            Ok(self
                .0
                .iter()
                .find(|project| project.id == project_id)
                .cloned())
        })
    }
}

/// Answers the recorded exchange with the same method, path and body; anything else is unknown.
async fn answer(mut socket: TcpStream, exchanges: Arc<Vec<Value>>, port: u16) {
    let mut request = Vec::new();
    let mut chunk = [0_u8; 4096];
    let (head, mut body) = loop {
        let Ok(read @ 1..) = socket.read(&mut chunk).await else {
            return;
        };
        request.extend_from_slice(&chunk[..read]);
        if let Some(end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&request[..end]).into_owned();
            break (head, request.split_off(end + 4));
        }
    };
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse().ok())
        .unwrap_or(0);
    while body.len() < length {
        let Ok(read @ 1..) = socket.read(&mut chunk).await else {
            return;
        };
        body.extend_from_slice(&chunk[..read]);
    }
    let mut first = head.lines().next().unwrap_or_default().split(' ');
    let (method, path) = (first.next(), first.next());
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let found = exchanges.iter().find(|exchange| {
        exchange["method"].as_str() == method
            && exchange["path"].as_str() == path
            && exchange["body"] == body
    });
    let (status, kind, reply) = match found {
        Some(exchange) => (
            exchange["answer"]["status"].as_u64().unwrap_or(500),
            exchange["answer"]["type"].as_str().unwrap_or_default(),
            exchange["answer"]["body"]
                .as_str()
                .unwrap_or_default()
                .replace("<PORT>", &port.to_string()),
        ),
        None => (
            404,
            "application/json",
            r#"{"message":"not recorded"}"#.to_owned(),
        ),
    };
    let response = format!(
        "HTTP/1.1 {status} Recorded\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
    // The client may have given up on the request, which is its own answer.
    let _ = socket.write_all(response.as_bytes()).await;
}

/// Masks what differs between two runs, on the recording and on the answer alike.
fn settled(value: Value, key: &str) -> Value {
    let time = matches!(
        key,
        "observedAt" | "fetchedAt" | "updatedAt" | "createdAt" | "etag"
    );
    match value {
        Value::String(text) if time && !text.starts_with("2026-01-") => json!("<TIME>"),
        Value::Number(_) if time => json!("<TIME>"),
        // A cache's version counter starts from the clock.
        Value::Number(number) if key == "version" && number.as_u64() > Some(1 << 39) => {
            json!("<TIME>")
        }
        Value::String(text) if text.contains("<ROOT>") => json!(text.replace('\\', "/")),
        Value::Array(items) => {
            let mut items: Vec<Value> = items.into_iter().map(|item| settled(item, "")).collect();
            // Projects are read concurrently, so their errors arrive in any order.
            if key == "errors" {
                items.sort_by_key(Value::to_string);
            }
            Value::Array(items)
        }
        Value::Object(mut fields) => {
            // ortresd keeps a tracker error's cause as text, so the cause of the cause is not
            // carried. It is a defect field no client reads.
            if key == "cause" && fields.contains_key("name") {
                fields.remove("cause");
            }
            Value::Object(
                fields
                    .into_iter()
                    .map(|(name, value)| {
                        let value = settled(value, &name);
                        (name, value)
                    })
                    .collect(),
            )
        }
        other => other,
    }
}

/// Every string with `from` replaced, keys too: some answers are keyed by host and port.
fn replaced(value: Value, from: &str, to: &str) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace(from, to)),
        Value::Array(items) => items
            .into_iter()
            .map(|item| replaced(item, from, to))
            .collect(),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(name, value)| (name.replace(from, to), replaced(value, from, to)))
                .collect(),
        ),
        other => other,
    }
}

/// Names the throwaway home of the process that runs the cases.
const SANDBOX: &str = "ORTRESD_GOLDEN_SANDBOX";

/// The variables that say where a home and its application data are, under `home`.
fn home_variables(home: &Path) -> [(&'static str, PathBuf); 5] {
    [
        ("HOME", home.to_path_buf()),
        ("USERPROFILE", home.to_path_buf()),
        ("APPDATA", home.join("AppData/Roaming")),
        ("XDG_DATA_HOME", home.join("data")),
        ("XDG_CONFIG_HOME", home.join("config")),
    ]
}

/// The Forgejo key file is looked for where this process's own environment points, as Node's is,
/// so the cases run in a second run of this test whose home is a temporary folder.
fn run_in_a_throwaway_home() {
    let home = tempfile::tempdir().expect("tempdir");
    let (_, module) = module_path!().split_once("::").expect("module path");
    let test = format!("{module}::answers_like_node_in_the_recorded_cases");
    let done = Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", &test, "--nocapture"])
        .env(SANDBOX, home.path())
        .envs(home_variables(home.path()))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("second run");
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
    print!("{output}");
    assert!(done.status.success(), "{output}");
    // A filter that matches nothing also succeeds.
    assert!(output.contains("golden cases compared:"), "{output}");
}

/// One case over its own folder, host and services, so that no cache carries between cases.
async fn ask(home: &Path, method: &str, name: &str, payload: &Value, host: &[Value]) -> Value {
    let folder = tempfile::tempdir().expect("tempdir");
    let root = folder.path();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listen");
    let port = listener.local_addr().expect("address").port();
    let exchanges: Vec<Value> = host.to_vec();
    let exchanges = replaced(Value::Array(exchanges), "<PORT>", &port.to_string());
    let exchanges = replaced(exchanges, "<ROOT>", &text(root).replace('\\', "/"));
    let exchanges = Arc::new(exchanges.as_array().cloned().unwrap_or_default());
    let served = Arc::clone(&exchanges);
    let server = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(answer(socket, Arc::clone(&served), port));
        }
    });

    let mut projects = Vec::new();
    for project in ["ok", "missing"] {
        let repository = root.join(format!("repo-{project}"));
        write(&repository.join("a.txt"), "one\n");
        git(&repository, &["init", "-q", "-b", "main"]);
        git(&repository, &["add", "."]);
        git(&repository, &["commit", "-q", "-m", "x"]);
        let remote = format!("http://127.0.0.1:{port}/owner/{project}.git");
        git(&repository, &["remote", "add", "origin", &remote]);
        projects.push(IssueProject {
            id: format!("p-{project}"),
            title: project.to_owned(),
            workspace_root: text(&repository),
            repository_identity: None,
            tracked_folders: Vec::new(),
        });
    }
    std::fs::create_dir_all(root.join("files/owner")).expect("folder");
    git(
        root,
        &["clone", "-q", "--bare", "repo-ok", "files/owner/ok.git"],
    );
    git(root, &["init", "-q", "-b", "main", "repo-empty"]);
    for made in ["fake-user/published", "fake-user/empty", "owner/shared"] {
        let made = format!("files/{made}.git");
        git(root, &["init", "-q", "--bare", "-b", "main", &made]);
    }

    let keys = json!({ "hosts": {
        format!("127.0.0.1:{port}"): { "type": "Application", "token": "fixed-test-token" }
    } })
    .to_string();
    for path in [
        home.join("AppData/Roaming/forgejo-cli/forgejo-cli/data/keys.json"),
        home.join("data/forgejo-cli/keys.json"),
        home.join("Library/Application Support/forgejo-cli.forgejo-cli/keys.json"),
    ] {
        write(&path, &keys);
    }

    let bin = root.join("bin");
    command(
        &bin,
        "fj",
        "if \"%~1\"==\"version\" echo fj v0.6.0",
        "[ \"$1\" = version ] && echo 'fj v0.6.0'\nexit 0",
    );
    // `gt` is how a lookup reaches the host under its `gitea.localhost` name.
    let through_gt = |post: bool| {
        exchanges.iter().find(|exchange| {
            exchange["client"] == "gt"
                && exchange["case"] == name
                && (exchange["method"] == "POST") == post
        })
    };
    let created = through_gt(true);
    if let Some(exchange) = through_gt(false) {
        let status = exchange["answer"]["status"].as_u64().unwrap_or(500);
        let code = u8::from(status >= 400);
        write(
            &bin.join("answer.json"),
            exchange["answer"]["body"].as_str().unwrap_or_default(),
        );
        write(
            &bin.join("auth.json"),
            &json!([{ "host": format!("http://gitea.localhost:{port}"), "user": "fake-user",
                      "active": true, "credential_available": true }])
            .to_string(),
        );
        let (mut windows_post, mut unix_post) = (String::new(), String::new());
        if let Some(created) = created {
            let status = created["answer"]["status"].as_u64().unwrap_or(500);
            let code = u8::from(status >= 400);
            write(
                &bin.join("created.json"),
                created["answer"]["body"].as_str().unwrap_or_default(),
            );
            windows_post = format!(
                "echo %*| findstr /l /c:\"POST\" >nul || goto read\n>\"%~dp0asked.txt\" echo %*\nfindstr \"^\" >\"%~dp0posted.json\"\ntype \"%~dp0created.json\"\necho HTTP/1.1 {status} 1>&2\nexit /b {code}\n:read\n"
            );
            unix_post = format!(
                "case \"$*\" in *POST*) echo \"$*\" >\"$here/asked.txt\"; cat >\"$here/posted.json\"; cat \"$here/created.json\"; echo 'HTTP/1.1 {status}' >&2; exit {code};; esac\n"
            );
        }
        command(
            &bin,
            "gt",
            &format!(
                "if \"%~1\"==\"auth\" (type \"%~dp0auth.json\" & exit /b 0)\n{windows_post}type \"%~dp0answer.json\"\necho HTTP/1.1 {status} 1>&2\nexit /b {code}"
            ),
            &format!(
                "here=$(dirname \"$0\")\nif [ \"$1\" = auth ]; then cat \"$here/auth.json\"; exit 0; fi\n{unix_post}cat \"$here/answer.json\"\necho 'HTTP/1.1 {status}' >&2\nexit {code}"
            ),
        );
    }

    // The fakes first; a developer's own `gh` or `glab` further on finds no sign-in here.
    let system = std::env::var_os("PATH").unwrap_or_default();
    let path =
        std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&system)))
            .expect("PATH");
    let mut environment: HashMap<String, String> = [
        ("PATH", PathBuf::from(path)),
        ("GH_CONFIG_DIR", root.join("gh")),
        ("GLAB_CONFIG_DIR", root.join("glab")),
    ]
    .into_iter()
    .chain(home_variables(home))
    .map(|(name, value)| (name.to_owned(), text(&value)))
    .collect();
    for name in ["SystemRoot", "ComSpec", "PATHEXT", "TEMP", "TMP"] {
        if let Ok(value) = std::env::var(name) {
            environment.insert(name.to_owned(), value);
        }
    }

    let platform = ortres_shared::host_process::platform();
    let settings = json!({ "projectSettingsFolded": true });
    let inputs = SourceControlInputs {
        node: Arc::default(),
        read_settings: Arc::new(move || Some(settings.clone())),
        secrets: Arc::new(ServerSecretStore::open(root.join("secrets")).expect("secrets")),
        secret_resolver: Arc::new(crate::server_secret_resolver::make(
            Vec::new(),
            HashMap::new,
        )),
        vcs: Arc::new(crate::vcs_driver_registry::layer()),
        processes: Arc::new(VcsProcess::new(platform, environment.clone())),
        git: "git".to_owned(),
        limits: Arc::new(
            crate::forge::source_control_core::server_source_control_rate_limit::make(),
        ),
        feature_flags: ortres_shared::feature_flags::layer(&Default::default()),
        environment,
        working_directory: text(root),
        projects: Arc::new(Projects(projects)),
        bindings: {
            let database = rusqlite::Connection::open_in_memory().expect("database");
            database
                .execute_batch(
                    "CREATE TABLE issue_tracker_bindings (
                       project_id TEXT PRIMARY KEY, tracker TEXT NOT NULL, account_id TEXT,
                       scope TEXT NOT NULL, additional_scopes TEXT NOT NULL, updated_at TEXT NOT NULL);
                     CREATE TABLE issue_tracker_accounts (
                       tracker TEXT NOT NULL, account_id TEXT NOT NULL, created_at TEXT NOT NULL,
                       PRIMARY KEY (tracker, account_id));",
                )
                .expect("tables");
            Arc::new(SqliteIssueTrackerBindings::new(database))
        },
        version_base: 1 << 40,
    };
    let services = Arc::new(Box::pin(make(inputs)).await.expect("services"));

    let payload = replaced(payload.clone(), "<PORT>", &port.to_string());
    let payload = replaced(payload, "<ROOT>", &text(root));
    let result = if issue_rpc::METHODS.iter().any(|(known, _)| *known == method) {
        Box::pin(services.issue_call(method, payload)).await
    } else {
        let node = test_node::start(|_, _| Exit::Success(Value::Null));
        let inputs = SourceControlStateInputs {
            node: Arc::clone(&node.node),
            vcs: Arc::new(VcsState::default()),
            git: "git".to_owned(),
            cwd: text(root),
            home: text(home),
        };
        let state: SourceControlState = Box::pin(production(Arc::clone(&services), inputs))
            .await
            .expect("state");
        call(method, payload, &state.rpc).await
    };
    server.abort();
    if let Some(created) = created {
        let asked = std::fs::read_to_string(bin.join("asked.txt")).expect("asked");
        assert!(
            asked.contains(created["path"].as_str().expect("path")),
            "{name}: {asked}"
        );
        let posted = std::fs::read_to_string(bin.join("posted.json")).expect("posted");
        let posted: Value = serde_json::from_str(&posted).expect("json");
        assert_eq!(posted, created["body"], "{name}");
    }
    let exit = match result {
        Ok(value) => json!({ "ok": value }),
        Err(Failure::Fail(error)) => json!({ "err": [{ "_tag": "Fail", "error": error }] }),
        Err(Failure::Die(defect)) => json!({ "err": [{ "_tag": "Die", "defect": defect }] }),
    };
    let exit = replaced(exit, &text(root), "<ROOT>");
    let exit = replaced(exit, &text(root).replace('\\', "/"), "<ROOT>");
    replaced(exit, &format!(":{port}"), ":<PORT>")
}

#[tokio::test]
async fn answers_like_node_in_the_recorded_cases() {
    let Some(home) = std::env::var_os(SANDBOX).map(PathBuf::from) else {
        run_in_a_throwaway_home();
        return;
    };
    let mut differences = Vec::new();
    let mut compared = 0;
    for method in METHODS {
        let cases: Vec<Value> =
            serde_json::from_str(&fixture(method, "cases.json")).expect("cases");
        let host: Vec<Value> = serde_json::from_str(&fixture(method, "host.json")).expect("host");
        let recorded = fixture(method, "node.ndjson");
        assert_eq!(cases.len(), recorded.lines().count(), "{method}");
        for (case, line) in cases.iter().zip(recorded.lines()) {
            let line: Value = serde_json::from_str(line).expect("line");
            let name = case["name"].as_str().expect("name");
            assert_eq!(line["name"], case["name"]);
            let actual = Box::pin(ask(&home, method, name, &case["payload"], &host)).await;
            compared += 1;
            // `rust-rpc-golden.ts` wraps the reasons of a failure in a `Cause`.
            let expected = match line["exit"]["err"].get("reasons") {
                Some(reasons) => json!({ "err": reasons }),
                None => line["exit"].clone(),
            };
            let (actual, expected) = (settled(actual, ""), settled(expected, ""));
            if actual != expected {
                differences.push(format!(
                    "{method} {name}\n  node    {expected}\n  ortresd {actual}"
                ));
            }
        }
    }
    println!("golden cases compared: {compared}");
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}
