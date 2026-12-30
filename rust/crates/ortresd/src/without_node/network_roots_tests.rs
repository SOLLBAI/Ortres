//! Projects on a share, and folders whose `.t3code/vcs.json` names a driver, on a server without
//! Node. Compares with `rust/fixtures/golden/network_roots/`, which holds what Node answered for
//! folders of this machine under its share name.

use std::path::Path;
use std::process::Command;

use ortres_fs::metadata::ServerDirs;
use ortres_fs::read_file::node_realpath;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use crate::projects_write_file::WriteFailure;
use crate::vcs_status::caches::Caches;
use crate::vcs_status::local::read_local_status;
use crate::{diff_contents, list_refs, projects_write_file, review_commits};

/// The folder of a run in a process of its own: `sort_alone` is for the whole process.
const CHILD: &str = "ORTRESD_NETWORK_ROOTS_TEST";
const TRUSTED: &str = "ORTRESD_NETWORK_ROOTS_TRUSTED";
const NAME: &str = "without_node::network_roots_tests::uses_a_repository_as_node_does";

fn golden() -> Value {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/network_roots/node.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn write(root: &str, files: &Value) {
    for (name, text) in files.as_object().unwrap() {
        let path = Path::new(root).join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text.as_str().unwrap()).unwrap();
    }
}

fn build(root: &str, setup: &Value) {
    let git = |name: &str, args: &[&str]| {
        let mut command = Command::new("git");
        command.arg("-C").arg(Path::new(root).join(name));
        command.args(["-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"]);
        for (key, value) in setup["env"].as_object().unwrap() {
            command.env(key, value.as_str().unwrap());
        }
        let output = command.args(args).output().unwrap();
        assert!(output.status.success(), "{name} {args:?}: {output:?}");
    };
    for name in setup["dirs"].as_array().unwrap() {
        std::fs::create_dir_all(Path::new(root).join(name.as_str().unwrap())).unwrap();
    }
    write(root, &setup["files"]);
    for (name, config) in setup["repositories"].as_object().unwrap() {
        std::fs::create_dir_all(Path::new(root).join(name)).unwrap();
        git(name, &["init", "-b", "main"]);
        git(name, &["config", "core.autocrlf", "false"]);
        if config.is_string() {
            let config_path = format!("{name}/.t3code/vcs.json");
            write(root, &json!({ config_path: config }));
        }
        git(name, &["add", "-A"]);
        git(name, &["commit", "--allow-empty", "-m", "first"]);
        git(name, &["branch", "topic"]);
    }
    git("ws", &["checkout", "-b", "work"]);
    write(root, &setup["second"]);
    git("ws", &["add", "-A"]);
    git("ws", &["commit", "-m", "second"]);
    for (link, target) in setup["links"].as_object().unwrap() {
        let made = Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(Path::new(root).join(link))
            .arg(Path::new(root).join(target.as_str().unwrap()))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
    write(root, &setup["after"]);
}

fn share_of(root: &str) -> String {
    format!(r"\\localhost\{}${}", &root[..1], &root[2..])
}

fn fill(value: &Value, root: &str) -> Value {
    let share = share_of(root);
    match value {
        Value::String(text) => json!(
            text.replace("<SHARE/>", &share.replace('\\', "/"))
                .replace("<SHARE>", &share)
                .replace("<ROOT>", root)
        ),
        Value::Array(values) => values.iter().map(|value| fill(value, root)).collect(),
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| (key.clone(), fill(value, root)))
            .collect(),
        value => value.clone(),
    }
}

/// `Err` for what fails, `None` for a method the other test compares.
async fn ask(
    caches: &Caches,
    server: &ServerDirs,
    method: &str,
    payload: &Value,
) -> Option<Result<Value, &'static str>> {
    let cwd = payload["cwd"].as_str().unwrap_or_default();
    let answer = match method {
        "vcs.listRefs" => list_refs::answer("git", payload)
            .await
            .map(|refs| refs.expect("every name sorts")),
        "localStatus" => read_local_status(caches, "git", cwd, true).await,
        "review.getBranchCommits" => {
            review_commits::answer("git", cwd, payload["baseRef"].as_str()).await
        }
        "review.getDiffFileContents" => diff_contents::answer("git", payload, server).await,
        "projects.writeFile" => {
            return Some(match projects_write_file::write(payload) {
                Ok(written) => Ok(json!({ "relativePath": written.relative_path })),
                Err(WriteFailure::OutsideWorkspace) => Err("WorkspacePathOutsideRootError"),
                Err(WriteFailure::ResolvesOutsideWorkspace) => Err("WorkspaceFilePathEscapeError"),
                Err(WriteFailure::Operation(_)) => Err("WorkspaceFileSystemOperationError"),
            });
        }
        _ => return None,
    };
    Some(answer.ok_or("unanswered"))
}

async fn compare(root: &str, trusted: bool) {
    let golden = golden();
    let (caches, state_dir) = (Caches::default(), Path::new(root).join("userdata"));
    let server = ServerDirs {
        secrets_dir: state_dir.join("secrets"),
        mtls_dir: state_dir.join("mtls"),
        state_dir,
    };
    let mut compared = 0;
    for case in golden["cases"].as_array().unwrap() {
        if (case["trusted"] == true) != trusted {
            continue;
        }
        let method = case["method"].as_str().unwrap();
        let payload = fill(&case["payload"], root);
        let Some(answered) = ask(&caches, &server, method, &payload).await else {
            continue;
        };
        let expected = match (case["exit"].get("ok"), method) {
            (Some(answer), _) => Ok(fill(answer, root)),
            (None, "projects.writeFile") => Err(case["exit"]["err"]["_tag"].as_str().unwrap()),
            (None, _) => Err("unanswered"),
        };
        assert_eq!(answered, expected, "{method} {payload} trusted: {trusted}");
        compared += 1;
    }
    assert_eq!(compared, if trusted { 23 } else { 28 });
}

#[test]
fn uses_a_repository_as_node_does() {
    if let Ok(root) = std::env::var(CHILD) {
        ortres_fs::collation::sort_alone("en-US");
        let trusted = std::env::var_os(TRUSTED).is_some();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        return runtime.block_on(compare(&root, trusted));
    }
    // Git trusts a repository on a share only when it is told to.
    for trusted in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = node_realpath(&dir.path().to_string_lossy()).unwrap();
        if std::fs::metadata(share_of(&root)).is_err() {
            eprintln!("skipped: this machine does not share its drives");
            return;
        }
        build(&root, &golden()["setup"]);
        let config = Path::new(&root).join("gitconfig");
        let trust = if trusted {
            "[safe]\n\tdirectory = *\n"
        } else {
            ""
        };
        std::fs::write(&config, trust).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([NAME, "--exact", "--nocapture"])
            .env(CHILD, &root)
            // GitHub's own machines trust every folder there.
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &config);
        if trusted {
            child.env(TRUSTED, "1");
        }
        let output = child.output().unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}\n{error}");
        assert!(said.contains("1 passed"), "{NAME} is not the name: {said}");
    }
}
