use futures::FutureExt as _;
use pretty_assertions::assert_eq;

use super::*;
use crate::owned_tables::testing::{TestTables, tables};

struct Server {
    bounds: ClientBounds,
    root: String,
    _tables: TestTables,
    _folder: tempfile::TempDir,
}

impl Server {
    fn path(&self, name: &str) -> String {
        joined(&self.root, name)
    }
}

fn joined(root: &str, name: &str) -> String {
    path_resolve(&[root, name])
}

fn git(cwd: &str, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {error}");
}

/// A project `web` that tracks `docs`, with a worktree `beside` that Git lists. Threads work in
/// `beside` and claim `foreign`, which is no worktree of the project.
fn server(is_without_node: bool) -> Server {
    let folder = tempfile::tempdir().unwrap();
    let root = node_realpath(&folder.path().to_string_lossy()).unwrap();
    for name in ["web", "docs", "foreign", "home", "serving/sub"] {
        std::fs::create_dir_all(joined(&root, name)).unwrap();
    }
    for name in ["base/worktrees/one", "older/two"] {
        std::fs::create_dir_all(joined(&root, name)).unwrap();
    }
    let web = joined(&root, "web");
    git(&web, &["init", "--quiet"]);
    git(&web, &["commit", "--quiet", "--allow-empty", "-m", "first"]);
    git(&web, &["worktree", "add", "--quiet", "../beside"]);

    let tables = tables().with_projects(&[("p", &web)]);
    let node = tables.node();
    let tracked = json!([{ "path": joined(&root, "docs") }]).to_string();
    node.execute(
        "UPDATE projection_projects SET tracked_folders_json = ?1",
        [tracked],
    )
    .unwrap();
    node.execute_batch(
        "CREATE TABLE orchestration_v2_projection_threads (
           thread_id TEXT PRIMARY KEY, project_id TEXT, payload_json TEXT, deleted_at TEXT)",
    )
    .unwrap();
    for name in ["beside", "foreign"] {
        let payload = json!({ "worktreePath": joined(&root, name) }).to_string();
        node.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES (?1, 'p', ?2, NULL)",
            [name, &payload],
        )
        .unwrap();
    }

    let vcs = Arc::new(VcsState::default());
    vcs.set_git(Some("git".to_owned()));
    if is_without_node {
        let folders = json!({
            "worktreesDir": joined(&root, "base/worktrees"), "home": joined(&root, "home"),
        });
        let settings = json!({
            "worktreesDirectory": "",
            "previousWorktreesDirectories": [joined(&root, "older")],
        });
        vcs.node().answer_here(Box::new(move |tag, _| {
            let answer = match tag {
                TASK_FOLDER_CONTEXT => folders.clone(),
                SETTINGS => settings.clone(),
                _ => return None,
            };
            Some(async move { Ok(answer) }.boxed())
        }));
    }
    Server {
        bounds: ClientBounds {
            db: tables.store(),
            vcs,
            server_cwd: Some(joined(&root, "serving")),
        },
        root,
        _tables: tables,
        _folder: folder,
    }
}

fn file(cwd: &str) -> Value {
    json!({ "cwd": cwd, "relativePath": "a.txt", "contents": "" })
}

#[tokio::test]
async fn knows_every_workspace_that_node_knows() {
    let server = server(true);
    for name in ["web", "docs", "beside", "base/worktrees/one", "older/two"] {
        let cwd = server.path(name);
        assert_eq!(
            server.bounds.review(DIFF_PREVIEW, &cwd).await,
            Ok(()),
            "{name}"
        );
        assert_eq!(server.bounds.write(&file(&cwd)).await, Ok(()), "{name}");
    }

    // A review may read where the server works; a write needs a workspace.
    let serving = server.path("serving/sub");
    assert_eq!(server.bounds.review(DIFF_PREVIEW, &serving).await, Ok(()));
    for name in ["serving/sub", "foreign", "home", "missing"] {
        let cwd = server.path(name);
        let refused = json!({
            "_tag": "ProjectWriteFileError",
            "cwd": cwd,
            "relativePath": "a.txt",
            "failure": "workspace_path_outside_root",
            "message": format!("Failed to write workspace file 'a.txt' in '{cwd}'."),
        });
        let written = server.bounds.write(&file(&cwd)).await;
        assert_eq!(written, Err(Failure::Fail(refused)), "{name}");
    }
    for name in ["foreign", "home", "missing"] {
        let cwd = server.path(name);
        let refused = json!({
            "_tag": "VcsRepositoryDetectionError",
            "operation": "ReviewService.getBranchCommits",
            "cwd": cwd,
            "detail": "Review commit list cwd must stay within the configured workspace root.",
        });
        let read = server.bounds.review(BRANCH_COMMITS, &cwd).await;
        assert_eq!(read, Err(Failure::Fail(refused)), "{name}");
    }
}

#[tokio::test]
async fn leaves_what_is_no_project_to_node() {
    let server = server(false);
    let (web, beside) = (server.path("web"), server.path("beside"));
    assert_eq!(server.bounds.review(DIFF_CONTENTS, &web).await, Ok(()));
    let handed_back = Err(hand_back_because(HandBack::NotInProject));
    assert_eq!(
        server.bounds.review(DIFF_CONTENTS, &beside).await,
        handed_back
    );
    assert_eq!(server.bounds.write(&file(&beside)).await, handed_back);
    let unread = server.bounds.not_read(&file(&web), ReadFailure::Binary);
    assert_eq!(unread, hand_back_because(HandBack::Io));
}

#[test]
fn says_why_a_file_is_not_shown() {
    let server = server(true);
    let failure = |failure| match server.bounds.not_read(&file("/w"), failure) {
        Failure::Fail(error) => (error["failure"].clone(), error["operation"].clone()),
        Failure::Die(defect) => panic!("{defect}"),
    };
    assert_eq!(
        failure(ReadFailure::Binary),
        (json!("binary_file"), Value::Null)
    );
    assert_eq!(
        failure(ReadFailure::WorkspaceUnreadable),
        (json!("operation_failed"), json!("realpath-workspace-root"))
    );
}
