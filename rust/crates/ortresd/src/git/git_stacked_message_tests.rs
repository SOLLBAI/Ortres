//! The cases of `fixtures/golden/git.runStackedAction/messages`: what a model writes, the feature
//! branch, and commits where something is staged or under way.

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::over_repositories::{FOLDER, Fixture, assert_answered, build};
use super::*;

const MESSAGES: &str = "messages";

fn written(payload: &Value) -> Value {
    if payload["stagedSummary"]
        .as_str()
        .is_some_and(|files| files.contains("broken.txt"))
    {
        let detail = "Codex CLI command failed: the model is down";
        return json!({
            "error": {
                "_tag": "TextGenerationError",
                "operation": "generateCommitMessage",
                "detail": detail,
            },
            "message": format!("Text generation failed in generateCommitMessage: {detail}"),
        });
    }
    let mut value = json!({ "subject": "Write the change", "body": "What it does." });
    if payload["includeBranch"] == true {
        value["branch"] = json!("Feature/New Thing");
    }
    json!({ "value": value })
}

fn written_fixture() -> Fixture {
    build("messages/repos.sh", |tag, payload| {
        (tag == COMMIT_TEXT).then(|| Exit::Success(written(payload)))
    })
}

fn payload(fixture: &Fixture, repo: &str) -> Value {
    let cwd = format!("{}/repos/{repo}", fixture.root);
    json!({ "actionId": "a", "cwd": cwd, "action": "commit" })
}

fn asked_for_a_message(fixture: &Fixture) -> Vec<Value> {
    (fixture.node.asked().into_iter())
        .filter(|(tag, _)| tag == COMMIT_TEXT)
        .map(|(_, payload)| payload)
        .collect()
}

#[tokio::test]
async fn answers_and_leaves_the_repository_as_node_does() {
    let fixture = written_fixture();
    let recorded = |file: &str| {
        let text = std::fs::read_to_string(format!("{FOLDER}/{MESSAGES}/{file}")).unwrap();
        text.replace("<root>", &fixture.root)
    };
    let cases: Vec<Value> = serde_json::from_str(&recorded("cases.json")).unwrap();
    let node = recorded("node.ndjson");
    assert_eq!((cases.len(), node.lines().count()), (31, 31));
    for (case, node) in cases.iter().zip(node.lines()) {
        let name = case["name"].as_str().unwrap();
        let mut node: Value = serde_json::from_str(node).unwrap();
        assert_eq!(node["name"], case["name"]);
        let (events, failure) = fixture.run(&case["payload"]).await;
        assert_answered(name, events, failure, &mut node);
        assert_eq!(fixture.held.load(Ordering::SeqCst), 0, "{name}");
        let state = format!("{FOLDER}/{MESSAGES}/state.sh");
        let cwd = case["payload"]["cwd"].as_str().unwrap();
        let left = Command::new("sh").args([&state, cwd]).output().unwrap();
        let left = String::from_utf8(left.stdout).unwrap();
        assert_eq!(left, node["left"].as_str().unwrap(), "{name}");
    }

    // Node's model read the same summary and the same patch.
    let prompts = recorded("prompts.ndjson");
    let asked = asked_for_a_message(&fixture);
    assert_eq!(asked.len(), prompts.lines().count());
    for (asked, prompt) in asked.iter().zip(prompts.lines()) {
        let prompt: String = serde_json::from_str(prompt).unwrap();
        let text = |key: &str| asked[key].as_str().unwrap();
        let read = format!(
            "Branch: {}\n\nStaged files:\n{}\n\nStaged patch:\n{}",
            text("branch"),
            text("stagedSummary"),
            text("stagedPatch").trim_end(),
        );
        assert!(prompt.contains(&read), "{prompt}\n---\n{read}");
        let names_a_branch = prompt.contains("keys: subject, body, branch");
        assert_eq!(asked["includeBranch"], json!(names_a_branch), "{prompt}");
    }
}

#[tokio::test]
async fn tells_the_model_whose_thread_asks() {
    let fixture = written_fixture();
    let mut payload = payload(&fixture, "written");
    payload["threadId"] = json!("thread");
    payload["projectId"] = json!("project");
    fixture.git("repos/written", &["checkout", "-q", "--detach"]);
    let (_, failure) = fixture.run(&payload).await;
    assert_eq!(failure, None);
    let asked = asked_for_a_message(&fixture).swap_remove(0);
    assert_eq!(
        json!([asked["threadId"], asked["projectId"], asked["branch"]]),
        json!(["thread", "project", null])
    );
}

fn git_of<'a>(progress: &'a Progress, cwd: &'a str, git: &'a str) -> CommitGit<'a> {
    CommitGit {
        git,
        cwd,
        file_paths: &[],
        progress,
    }
}

#[tokio::test]
async fn a_look_leaves_nothing_behind_and_cuts_a_long_patch() {
    let fixture = written_fixture();
    let cwd = format!("{}/repos/written", fixture.root);
    std::fs::write(format!("{cwd}/long.txt"), "word \n".repeat(20_000)).unwrap();
    fixture.git("repos/written", &["update-index", "--split-index"]);
    let index = || std::fs::read(format!("{cwd}/.git/index")).unwrap();
    let state = || {
        let objects = fixture.git("repos/written", &["count-objects", "-v"]);
        (index(), objects)
    };
    let before = state();
    let (events, _received) = mpsc::unbounded_channel();
    let progress = Progress {
        events,
        action_id: "a".to_owned(),
        cwd: cwd.clone(),
        kind: Kind::Commit,
    };
    let looked = git_of(&progress, &cwd, "git").prepare(true).await;
    let looked = looked.ok().unwrap().unwrap();
    assert_eq!(state(), before);
    let files = "M\ta.txt\nA\tlong.txt\nA\tnew.txt\nM\tsub/b.txt";
    assert_eq!(looked.summary, files);
    assert_eq!(looked.patch.len(), 49_000 + "\n\n[truncated]".len());
}

/// Before 2.25 Git takes no pathspecs from its stdin.
#[cfg(unix)]
#[tokio::test]
async fn names_the_files_to_an_old_git() {
    use std::os::unix::fs::PermissionsExt as _;
    let fixture = written_fixture();
    let old = format!("{}/bin/old-git", fixture.root);
    let script = "#!/bin/sh\ncase \"$*\" in\n  version) echo 'git version 2.24.0' ;;\n  *--pathspec-from-file*) exit 129 ;;\n  *) exec git \"$@\" ;;\nesac\n";
    std::fs::write(&old, script).unwrap();
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
    for repo in ["picked", "kept"] {
        let mut payload = payload(&fixture, repo);
        payload["commitMessage"] = json!("Some");
        payload["filePaths"] = json!(["sub/b.txt"]);
        let input = ActionInput::read(&payload).unwrap();
        let mut items = stream(None, Arc::clone(&fixture.vcs), old.clone(), input);
        while let Some(item) = items.next().await {
            assert!(item.is_ok(), "{repo}: {item:?}");
        }
        let shown = ["show", "--format=%s", "--name-only"];
        let committed = fixture.git(&format!("repos/{repo}"), &shown);
        assert_eq!(committed.trim(), "Some\n\nsub/b.txt", "{repo}");
    }
}

#[tokio::test]
async fn writes_nothing_for_a_caller_that_left_the_model() {
    for feature_branch in [false, true] {
        let fixture = written_fixture();
        let mut payload = payload(&fixture, "staged");
        payload["featureBranch"] = json!(feature_branch);
        let state = || {
            let status = ["status", "--porcelain=v1", "--branch"];
            let refs = fixture.git("repos/staged", &["for-each-ref"]);
            (fixture.git("repos/staged", &status), refs)
        };
        let before = state();
        let mut items = fixture.start(&payload);
        // The phase in which the model is asked.
        for _ in 0..2 {
            items.next().await.unwrap().unwrap();
        }
        drop(items);
        fixture.released().await;
        assert_eq!(state(), before);
    }
}

/// What a checkout began is finished, and nothing follows it.
#[tokio::test]
async fn finishes_the_switch_of_a_caller_that_left() {
    let fixture = written_fixture();
    let (started, go) = (
        format!("{}/started", fixture.root),
        format!("{}/go", fixture.root),
    );
    let hook = format!("{}/repos/unswitched/.git/hooks/post-checkout", fixture.root);
    let script = format!("#!/bin/sh\n: > '{started}'\nwhile [ ! -f '{go}' ]; do sleep 0.1; done\n");
    std::fs::write(&hook, script).unwrap();
    let head = fixture.head("repos/unswitched");
    let mut payload = payload(&fixture, "unswitched");
    payload["commitMessage"] = json!("Fix the thing");
    payload["featureBranch"] = json!(true);
    let mut items = fixture.start(&payload);
    while !Path::new(&started).exists() {
        // Nothing arrives while the hook runs, so this only drives the stream.
        let waited = tokio::time::timeout(Duration::from_millis(20), items.next()).await;
        assert!(!matches!(waited, Ok(None)), "the action ended by itself");
    }
    drop(items);
    std::fs::write(&go, "").unwrap();
    fixture.released().await;
    assert_eq!(fixture.head("repos/unswitched"), head);
    let status = fixture.git(
        "repos/unswitched",
        &["status", "--porcelain=v1", "--branch"],
    );
    assert_eq!(
        status.trim(),
        "## feature/fix-the-thing\n M a.txt\n M sub/b.txt\n?? new.txt"
    );
}

#[tokio::test]
async fn commits_nothing_once_the_checkout_went_to_somebody_else() {
    let lost = Arc::new(AtomicBool::new(false));
    let is_lost = Arc::clone(&lost);
    let fixture = build("messages/repos.sh", move |tag, payload| match tag {
        COMMIT_TEXT => {
            is_lost.store(true, Ordering::SeqCst);
            Some(Exit::Success(written(payload)))
        }
        "vcsWriteLeaseRenew" if is_lost.load(Ordering::SeqCst) => Some(Exit::Success(json!(false))),
        _ => None,
    });
    let head = fixture.head("repos/staged");
    let (_, failure) = fixture.run(&payload(&fixture, "staged")).await;
    assert!(lost.load(Ordering::SeqCst));
    let Some(Failure::Fail(error)) = failure else {
        panic!("{failure:?}");
    };
    assert_eq!(error["detail"], LEASE_LOST);
    assert_eq!(fixture.head("repos/staged"), head);
    let status = fixture.git("repos/staged", &["status", "--porcelain"]);
    assert_eq!(status, "M  a.txt\n M sub/b.txt\n?? new.txt");
}

#[tokio::test]
async fn refuses_conflict_markers_that_a_diff_attribute_hides() {
    let fixture = written_fixture();
    let attributes = format!("{}/repos/conflicted/.git/info/attributes", fixture.root);
    std::fs::write(&attributes, "a.txt -diff\n").unwrap();
    let mut conflicted = payload(&fixture, "conflicted");
    conflicted["commitMessage"] = json!("Finish merge");
    let head = fixture.head("repos/conflicted");
    let unmerged = fixture.git("repos/conflicted", &["ls-files", "--unmerged"]);
    let (_, failure) = fixture.run(&conflicted).await;
    let Some(Failure::Fail(error)) = failure else {
        panic!("{failure:?}");
    };
    assert_eq!(
        error["detail"],
        "Cannot commit with unresolved merge conflicts in a.txt. Resolve them, then commit."
    );
    assert_eq!(fixture.head("repos/conflicted"), head);
    assert_eq!(
        fixture.git("repos/conflicted", &["ls-files", "--unmerged"]),
        unmerged
    );

    let attributes = format!("{}/repos/headed/.git/info/attributes", fixture.root);
    std::fs::write(&attributes, "a.txt -diff\n").unwrap();
    let mut headed = payload(&fixture, "headed");
    headed["commitMessage"] = json!("Finish merge");
    let (_, failure) = fixture.run(&headed).await;
    assert_eq!(failure, None);
    assert_eq!(
        fixture.git("repos/headed", &["show", "HEAD:a.txt"]),
        "Title\n=======\ntext"
    );
}
