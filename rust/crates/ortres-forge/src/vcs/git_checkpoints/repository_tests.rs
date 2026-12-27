use pretty_assertions::assert_eq;

use super::super::test_repository::{TestRepository, error_of};
use super::*;

const CHECKPOINT_REF: &str = "refs/t3/checkpoints/test";

fn checkpoints() -> GitCheckpoints {
    GitCheckpoints::new("git")
}

async fn kept(repository: &TestRepository, paths: &[&str]) -> Vec<String> {
    let paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
    let kept = checkpoints();
    let kept = kept.filter_ignored_paths(&repository.cwd(), &paths).await;
    kept.unwrap()
}

#[tokio::test]
async fn filter_ignored_paths_treats_leading_colon_paths_literally_and_preserves_prefixes() {
    let repository = TestRepository::new();
    repository.write(".gitignore", ":ignored\nshadow\nplain.log\n");
    let paths = [
        ":ignored",
        ":shadow",
        ":(foo)",
        "keep.ts",
        "plain.log",
        "./plain.log",
    ];
    let kept = kept(&repository, &paths).await;
    assert_eq!(kept, [":shadow", ":(foo)", "keep.ts"]);
}

#[tokio::test]
async fn filters_ignored_paths() {
    let repository = TestRepository::new();
    repository.write(".gitignore", "*.log\n");
    let paths = ["keep.ts", "debug.log", "nested/error.log"];
    assert_eq!(kept(&repository, &paths).await, ["keep.ts"]);
}

#[tokio::test]
async fn returns_empty_input_unchanged() {
    // Nothing is asked of a folder that is not even a repository.
    let kept = checkpoints().filter_ignored_paths("/gone", &[]).await;
    assert_eq!(kept, Ok(Vec::new()));
}

#[tokio::test]
async fn filters_more_paths_than_one_git_takes() {
    let repository = TestRepository::new();
    repository.write(".gitignore", "*.log\n");
    let name = "n".repeat(100);
    let paths: Vec<String> = (0..6_000)
        .map(|index| match index % 2 {
            0 => format!("{name}-{index}.log"),
            _ => format!("{name}-{index}.ts"),
        })
        .collect();
    assert!(check_ignore_inputs(&paths).len() > 1);
    let kept = checkpoints();
    let kept = kept.filter_ignored_paths(&repository.cwd(), &paths).await;
    let expected: Vec<String> = (paths.iter())
        .filter(|path| path.ends_with(".ts"))
        .cloned()
        .collect();
    assert_eq!(kept.unwrap(), expected);
}

#[test]
fn an_input_ends_before_the_path_that_makes_it_too_long() {
    let half = "x".repeat(GIT_CHECK_IGNORE_MAX_STDIN_BYTES / 2 - 3);
    let whole = "x".repeat(GIT_CHECK_IGNORE_MAX_STDIN_BYTES);
    let lengths = |paths: &[&String]| {
        let paths: Vec<String> = paths.iter().map(|path| (*path).clone()).collect();
        let inputs = check_ignore_inputs(&paths);
        inputs.iter().map(Vec::len).collect::<Vec<_>>()
    };
    let max = GIT_CHECK_IGNORE_MAX_STDIN_BYTES;
    assert_eq!(lengths(&[&half, &half, &half]), [max, max / 2]);
    assert_eq!(
        lengths(&[&half, &whole, &half]),
        [max / 2, max + 3, max / 2]
    );
}

#[test]
fn an_entry_the_limit_cut_is_left_out() {
    let split = split_null_separated_paths;
    assert_eq!(split(b"a\0b\0", false), [b"a", b"b"]);
    assert_eq!(split(b"a\0b", false), [b"a", b"b"]);
    assert_eq!(split(b"a\0b", true), [b"a"]);
    assert_eq!(split(b"a\0b\0", true), [b"a", b"b"]);
    assert!(split(b"", false).is_empty());
}

/// What Node answers with `/` between the folders, as Git writes it.
fn slashes(path: &str) -> String {
    path.replace('\\', "/")
}

#[tokio::test]
async fn reads_the_repository_of_a_capture_with_and_without_a_commit() {
    let repository = TestRepository::new();
    repository.write("nested/file.txt", "file\n");
    let root = slashes(&real_path(&repository.cwd()).unwrap());
    let nested = repository.path().join("nested");
    let read = || async {
        let checkpoints = checkpoints();
        let read = checkpoints.capture_repository(nested.to_str().unwrap());
        read.await.unwrap()
    };
    let mut expected = CaptureRepository {
        git_common_dir: format!("{root}/.git"),
        index_path: Some(format!("{root}/.git/index")),
        top_level: Some(root),
        prefix: "nested/".to_owned(),
        head_exists: false,
        head: None,
    };
    assert_eq!(read().await, expected);
    repository.commit_all("initial");
    expected.head_exists = true;
    expected.head = Some(repository.git(&["rev-parse", "HEAD"]).trim().to_owned());
    assert_eq!(read().await, expected);
}

#[tokio::test]
async fn a_capture_outside_a_repository_fails_with_the_common_dir_lookup_error() {
    let folder = tempfile::tempdir().unwrap();
    let cwd = folder.path().to_str().unwrap();
    let error = error_of(checkpoints().capture_repository(cwd).await);
    assert_eq!(error["_tag"], "VcsProcessExitError");
    assert_eq!(
        error["operation"],
        "GitVcsDriver.checkpoints.resolveGitCommonDir"
    );
    assert_eq!(error["exitCode"], 128);
}

/// Windows allows no newline in a name.
#[cfg(unix)]
#[tokio::test]
async fn reads_a_repository_whose_path_contains_a_newline() {
    let parent = tempfile::tempdir().unwrap();
    let cwd = parent.path().join("new\nline ");
    std::fs::create_dir_all(cwd.join("nested ")).unwrap();
    let cwd = cwd.to_str().unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}");
    };
    git(&["init", "-q"]);
    let nested = format!("{cwd}/nested ");
    let mut expected = CaptureRepository {
        git_common_dir: format!("{}/.git", real_path(cwd).unwrap()),
        index_path: None,
        top_level: None,
        prefix: "nested /".to_owned(),
        head_exists: false,
        head: None,
    };
    let read = checkpoints().capture_repository(&nested).await;
    assert_eq!(read.unwrap(), expected);
    git(&["commit", "-q", "--allow-empty", "-m", "initial"]);
    expected.head_exists = true;
    let read = checkpoints().capture_repository(&nested).await;
    assert_eq!(read.unwrap(), expected);
}

#[tokio::test]
async fn finds_the_commits_of_head_and_of_a_checkpoint() {
    let repository = TestRepository::new();
    let cwd = repository.cwd();
    let checkpoints = checkpoints();
    assert_eq!(checkpoints.resolve_head_commit(&cwd).await, Ok(None));
    assert_eq!(checkpoints.has_head_commit(&cwd, &[]).await, Ok(false));
    repository.commit_all("initial");
    let head = Some(repository.git(&["rev-parse", "HEAD"]).trim().to_owned());
    assert_eq!(
        checkpoints.resolve_head_commit(&cwd).await,
        Ok(head.clone())
    );
    assert_eq!(checkpoints.has_head_commit(&cwd, &[]).await, Ok(true));
    let resolve = || checkpoints.resolve_checkpoint_commit(&cwd, CHECKPOINT_REF);
    assert_eq!(resolve().await, Ok(None));
    repository.git(&["update-ref", CHECKPOINT_REF, "HEAD"]);
    assert_eq!(resolve().await, Ok(head));
}

#[tokio::test]
async fn reads_an_absent_checkpoint_ref_as_absent_despite_a_git_warning() {
    let repository = TestRepository::new();
    // Valid legacy config that makes every Git command print a deprecation warning.
    repository.git(&["config", "core.fsyncObjectFiles", "true"]);
    let checkpoints = checkpoints();
    let cwd = repository.cwd();
    let commit = checkpoints.resolve_checkpoint_commit(&cwd, CHECKPOINT_REF);
    assert_eq!(commit.await, Ok(None));
}

/// The program is a shell script, which Windows does not run as `git`.
#[cfg(unix)]
#[tokio::test]
async fn fails_a_checkpoint_ref_lookup_when_git_cannot_read_its_object() {
    let folder = tempfile::tempdir().unwrap();
    let program = folder.path().join("git");
    let stderr = "error: unable to open loose object 0733271782d6: Permission denied";
    crate::test_program::write_program(
        &program,
        format!("#!/bin/sh\necho '{stderr}' >&2\nexit 1\n"),
    );
    let checkpoints = GitCheckpoints::new(program.to_str().unwrap());
    let commit = checkpoints.resolve_checkpoint_commit("/repo", CHECKPOINT_REF);
    assert_eq!(
        error_of(commit.await),
        serde_json::json!({
            "_tag": "VcsProcessExitError",
            "operation": "GitVcsDriver.checkpoints.resolveCheckpointCommit",
            "command": "git rev-parse",
            "cwd": "/repo",
            "exitCode": 1,
            "detail": stderr,
        })
    );
}

#[tokio::test]
async fn lists_the_submodules_inside_a_nested_workspace_only() {
    let library = TestRepository::new();
    library.commit_all("initial");
    let repository = TestRepository::new();
    repository.commit_all("initial");
    let add = |path: &str| {
        let url = library.cwd();
        repository.git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &url,
            path,
        ])
    };
    add("outside");
    add("nested/in side");
    let folder = |path: &[&str]| {
        let mut folder = repository.path().to_owned();
        folder.extend(path);
        folder.to_str().unwrap().to_owned()
    };
    let checkpoints = checkpoints();
    let all = checkpoints.list_submodules(&repository.cwd()).await;
    let inside = folder(&["nested", "in side"]);
    assert_eq!(all, Ok(vec![inside.clone(), folder(&["outside"])]));
    let nested = checkpoints.list_submodules(&folder(&["nested"])).await;
    assert_eq!(nested, Ok(vec![inside]));
}
