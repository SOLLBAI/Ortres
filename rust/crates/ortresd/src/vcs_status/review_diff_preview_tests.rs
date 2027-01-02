//! The preview cases of `GitVcsDriverCore.test.ts`, against real repositories.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::*;
use pretty_assertions::assert_eq;
use std::process::Command;
use tempfile::TempDir;

struct Repo {
    dir: TempDir,
    caches: Caches,
    previews: TrackedPreviews,
}

fn git_command(cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    command.args(args).current_dir(cwd);
    command
}

fn git_in(cwd: &Path, args: &[&str]) -> String {
    let output = git_command(cwd, args).output().expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn configure(cwd: &Path) {
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.test"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        git_in(cwd, &["config", key, value]);
    }
}

fn init_with_commit(cwd: &Path) {
    git_in(cwd, &["init", "-q", "-b", "main"]);
    configure(cwd);
    std::fs::write(cwd.join("README.md"), "# test\n").unwrap();
    git_in(cwd, &["add", "."]);
    git_in(cwd, &["commit", "-q", "-m", "initial"]);
}

impl Repo {
    fn bare_folder() -> Self {
        Repo {
            dir: tempfile::tempdir().unwrap(),
            caches: Caches::default(),
            previews: TrackedPreviews::default(),
        }
    }

    fn new() -> Self {
        let repo = Self::bare_folder();
        init_with_commit(repo.path());
        repo
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(self.path(), args)
    }

    fn write(&self, name: &str, contents: impl AsRef<[u8]>) {
        let path = self.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "."]);
        self.git(&["commit", "-q", "-m", message]);
    }

    async fn try_at(&self, cwd: &Path, mut input: Value) -> Option<Value> {
        input["cwd"] = json!(cwd.to_str().unwrap());
        assert!(is_valid_input(&input), "{input}");
        answer("git", &self.caches, &self.previews, &input).await
    }

    async fn at(&self, cwd: &Path, input: Value) -> Value {
        self.try_at(cwd, input).await.expect("answered in Rust")
    }

    async fn preview(&self, input: Value) -> Value {
        self.at(self.path(), input).await
    }
}

fn source<'a>(preview: &'a Value, kind: &str) -> &'a Value {
    preview["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|source| source["kind"] == kind)
        .unwrap_or_else(|| panic!("no {kind} source"))
}

fn diff<'a>(preview: &'a Value, kind: &str) -> &'a str {
    source(preview, kind)["diff"].as_str().unwrap()
}

fn stat(path: &str, change: &str, additions: u64, deletions: u64) -> Value {
    json!({
        "path": path,
        "previousPath": null,
        "changeType": change,
        "additions": additions,
        "deletions": deletions,
    })
}

fn file(path: &str, kind: &str) -> Value {
    json!({ "path": path, "previousPath": null, "sourceKind": kind })
}

fn assert_has(text: &str, parts: &[&str]) {
    for part in parts {
        assert!(text.contains(part), "missing {part:?} in\n{text}");
    }
}

#[test]
fn validates_input_like_the_schema() {
    let with = |key: &str, value: Value| {
        let mut input = json!({ "cwd": "C:/p" });
        input[key] = value;
        input
    };
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let file_with = |key: &str, value: Value| {
        let mut file = file("a", "commit");
        file[key] = value;
        with("file", file)
    };
    for good in [
        json!({ "cwd": "C:/p" }),
        with("baseRef", json!("main")),
        with("baseRef", json!("\u{3000}main")),
        with("mergeBase", json!("HEAD")),
        with("mergeBase", json!(sha)),
        with("commitSha", json!("abc")),
        with("completionToken", json!("")),
        with("metadataOnly", json!(true)),
        with("sourceKind", json!("branch-range")),
        file_with("changeType", json!("new")),
        file_with("previousPath", json!(" b")),
    ] {
        assert!(is_valid_input(&good), "{good}");
    }
    for forwarded in [
        json!({}),
        with("cwd", json!(" C:/p")),
        with("cwd", json!("")),
        with("baseRef", json!(" main")),
        with("baseRef", Value::Null),
        with("mergeBase", json!("main")),
        with("mergeBase", json!(sha.to_uppercase())),
        with("commitSha", json!(" ")),
        with("trackedOnly", json!("yes")),
        with("sourceKind", json!("commit")),
        with("file", Value::Null),
        with("file", json!({ "path": "a", "sourceKind": "commit" })),
        file_with("path", json!("")),
        file_with("previousPath", json!("")),
        file_with("sourceKind", json!("other")),
        file_with("changeType", json!("moved")),
    ] {
        assert!(!is_valid_input(&forwarded), "{forwarded}");
    }
}

#[test]
fn parses_raw_and_numstat_records() {
    let stdout = [
        ":100644 100644 aaa bbb M",
        "a.txt",
        ":100644 100644 aaa aaa R100",
        "old.txt",
        "new.txt",
        ":000000 100644 000 ccc A",
        "tab\tand\nline",
        "3\t1\ta.txt",
        "0\t0\t",
        "old.txt",
        "new.txt",
        "-\t-\ttab\tand\nline",
        "",
    ]
    .join("\0");
    let files: Vec<Value> = parse_numstat(&stdout)
        .unwrap()
        .iter()
        .map(FileStat::to_json)
        .collect();
    let mut renamed = stat("new.txt", "rename-pure", 0, 0);
    renamed["previousPath"] = json!("old.txt");
    assert_eq!(
        files,
        [
            stat("a.txt", "change", 3, 1),
            renamed,
            stat("tab\tand\nline", "new", 0, 0),
        ]
    );
    // Without --raw the change type is left out.
    let plain = parse_numstat("1\t0\ta\0").unwrap();
    assert_eq!(
        plain[0].to_json().to_string(),
        r#"{"path":"a","previousPath":null,"additions":1,"deletions":0}"#
    );
    // Node's hash of `JSON.stringify(["", []])`.
    assert_eq!(
        hash_diff("", &[]).unwrap(),
        hex::encode(Sha256::digest(br#"["",[]]"#))
    );
}

#[tokio::test]
async fn reads_a_manifest_beyond_one_megabyte() {
    let stats: String = (0..5000)
        .map(|index| format!("1\t0\t{}-{index}.txt\0", "a".repeat(220)))
        .collect();
    assert!(stats.len() > 1024 * 1024);
    let files = parse_numstat(&stats).unwrap();
    assert_eq!(files.len(), 5000);
    assert_eq!(files.iter().map(|file| file.additions).sum::<u64>(), 5000);
}

#[tokio::test]
async fn diffs_a_root_commit_but_not_a_shallow_boundary() {
    let upstream = Repo::new();
    let root = upstream.git(&["rev-parse", "HEAD"]);
    let full = upstream.preview(json!({ "commitSha": root })).await;
    let commit = source(&full, "commit");
    assert_eq!(
        commit["baseRef"],
        json!("4b825dc642cb6eb9a060e54bf8d69288fbee4904")
    );
    assert_eq!(commit["commitSubject"], json!("initial"));
    assert_eq!(commit["title"], json!(format!("Commit {}", &root[..7])));
    assert_has(diff(&full, "commit"), &["+# test"]);
    let metadata = upstream
        .preview(json!({ "commitSha": root, "metadataOnly": true }))
        .await;
    let deferred = source(&metadata, "commit");
    assert_eq!(deferred["files"], commit["files"]);
    assert_eq!(deferred["patchesDeferred"], json!(true));
    assert_eq!(deferred["diff"], json!(""));

    upstream.write("README.md", "# boundary\n");
    upstream.commit("boundary");
    let sha = upstream.git(&["rev-parse", "HEAD"]);
    let clone = Repo::bare_folder();
    let path = upstream.path().to_str().unwrap().replace('\\', "/");
    let url = format!("file:///{}", path.trim_start_matches('/'));
    clone.git(&["clone", "-q", "--depth=1", &url, "."]);
    assert_eq!(clone.git(&["rev-parse", "--is-shallow-repository"]), "true");
    let refused = clone.try_at(clone.path(), json!({ "commitSha": sha }));
    assert_eq!(refused.await, None);
}

#[tokio::test]
async fn previews_a_merge_against_its_first_parent() {
    let repo = Repo::new();
    repo.git(&["checkout", "-q", "-b", "feature/merge-preview"]);
    repo.git(&["checkout", "-q", "-b", "feature/side"]);
    repo.write("README.md", "# side commit\n");
    repo.commit("side change");
    repo.git(&["checkout", "-q", "feature/merge-preview"]);
    repo.write("feature.txt", "feature commit\n");
    repo.commit("feature change");
    let first_parent = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["merge", "-q", "--no-ff", "--no-edit", "feature/side"]);
    let merge = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["checkout", "-q", "-b", "feature/elsewhere", "main"]);
    repo.write("elsewhere.txt", "elsewhere\n");
    repo.commit("elsewhere change");
    let elsewhere = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["checkout", "-q", "feature/merge-preview"]);
    repo.write("README.md", "# dirty tree\n");

    let other = repo.preview(json!({ "commitSha": elsewhere })).await;
    assert_eq!(
        source(&other, "commit")["files"],
        json!([stat("elsewhere.txt", "new", 1, 0)])
    );
    let preview = repo
        .preview(json!({ "baseRef": "main", "commitSha": merge }))
        .await;
    let commit = source(&preview, "commit");
    assert_eq!(commit["baseRef"], json!(first_parent));
    assert_eq!(commit["headRef"], json!(merge));
    assert_eq!(commit["files"], json!([stat("README.md", "change", 1, 1)]));
    let patch = diff(&preview, "commit");
    assert_has(patch, &["+# side commit"]);
    assert!(!patch.contains("dirty tree") && !patch.contains("feature.txt"));
    let one = repo
        .preview(json!({ "commitSha": merge, "file": file("README.md", "commit") }))
        .await;
    assert_has(diff(&one, "commit"), &["+# side commit"]);
}

#[tokio::test]
async fn refuses_commit_requests_node_reports_as_errors() {
    let repo = Repo::new();
    let sha = repo.git(&["rev-parse", "HEAD"]);
    for input in [
        json!({ "commitSha": "HEAD" }),
        json!({ "commitSha": "0".repeat(40) }),
        json!({ "file": file("README.md", "commit") }),
        json!({ "commitSha": sha, "file": file("README.md", "working-tree") }),
    ] {
        assert_eq!(repo.try_at(repo.path(), input).await, None);
    }
}

#[tokio::test]
async fn loads_repository_relative_files_from_nested_folders() {
    let repo = Repo::new();
    repo.git(&["checkout", "-q", "-b", "feature/nested"]);
    repo.write("nested/tracked.txt", "committed\n");
    repo.commit("nested file");
    repo.write("nested/tracked.txt", "changed\n");
    repo.write("untracked.txt", "new\n");
    let nested = repo.path().join("nested");
    let clone = nested.join("clone");
    std::fs::create_dir(&clone).unwrap();
    init_with_commit(&clone);
    let preview = repo.at(&nested, json!({ "baseRef": "main" })).await;
    assert_eq!(
        source(&preview, "working-tree")["files"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    for kind in ["working-tree", "branch-range"] {
        for listed in source(&preview, kind)["files"].as_array().unwrap() {
            let scoped = repo
                .at(
                    &nested,
                    json!({
                        "baseRef": "main",
                        "file": {
                            "path": listed["path"],
                            "previousPath": listed["previousPath"],
                            "sourceKind": kind,
                            "changeType": listed["changeType"],
                        },
                    }),
                )
                .await;
            assert_eq!(source(&scoped, kind)["files"], json!([listed]));
            let name = format!("b/{}", listed["path"].as_str().unwrap());
            assert_has(diff(&scoped, kind), &[&name]);
        }
    }
}

#[tokio::test]
async fn rereads_untracked_files_when_the_tracked_hint_is_stale() {
    let repo = Repo::new();
    repo.write("tracked.txt", "one\n");
    repo.commit("tracked");
    repo.write("tracked.txt", "two\n");
    repo.write("README.md", "dirty\n");
    let hinted = |path: &str| {
        let mut file = file(path, "working-tree");
        file["changeType"] = json!("change");
        json!({ "file": file })
    };
    let tracked = repo.preview(hinted("tracked.txt")).await;
    assert_has(diff(&tracked, "working-tree"), &["+two"]);
    repo.git(&["rm", "--cached", "-q", "README.md"]);
    let stale = repo.preview(hinted("README.md")).await;
    let plain = repo
        .preview(json!({ "file": file("README.md", "working-tree") }))
        .await;
    assert_eq!(stale["sources"], plain["sources"]);
}

#[tokio::test]
async fn hands_back_disagreeing_source_selectors() {
    let repo = Repo::new();
    for (kind, file_kind) in [
        ("working-tree", "branch-range"),
        ("branch-range", "working-tree"),
    ] {
        let input = json!({ "sourceKind": kind, "file": file("README.md", file_kind) });
        assert_eq!(repo.try_at(repo.path(), input).await, None);
    }
}

#[tokio::test]
async fn answers_no_sources_outside_a_work_tree() {
    let folder = Repo::bare_folder();
    let input = json!({ "file": file("README.md", "working-tree") });
    let preview = folder.preview(input.clone()).await;
    assert_eq!(preview["sources"], json!([]));
    assert_eq!(preview["cwd"], json!(folder.path().to_str().unwrap()));
    // Node reports a missing folder itself.
    let missing = folder.path().join("missing");
    assert_eq!(folder.try_at(&missing, input).await, None);
}

#[tokio::test]
async fn previews_tracked_changes_first() {
    let repo = Repo::new();
    repo.write("README.md", "changed\n");
    repo.write("new.txt", "untracked\n");
    let mut input = json!({ "sourceKind": "working-tree", "trackedOnly": true });
    let preview = repo.preview(input.clone()).await;
    assert_eq!(preview["incomplete"], json!(true));
    assert_eq!(preview["sources"].as_array().unwrap().len(), 1);
    let patch = diff(&preview, "working-tree");
    assert_has(patch, &["+changed"]);
    assert!(!patch.contains("untracked"));
    input["metadataOnly"] = json!(true);
    let metadata = repo.preview(input).await;
    let deferred = source(&metadata, "working-tree");
    assert_eq!(deferred["files"], source(&preview, "working-tree")["files"]);
    assert_eq!(deferred["patchesDeferred"], json!(true));
    assert_eq!(deferred["diff"], json!(""));
    let complete = repo.preview(json!({ "sourceKind": "working-tree" })).await;
    assert_eq!(complete.get("incomplete"), None);
    assert_has(diff(&complete, "working-tree"), &["+untracked"]);
    let refreshed = repo
        .preview(json!({
            "baseRef": "missing-base",
            "sourceKind": "working-tree",
            "trackedOnly": true,
        }))
        .await;
    assert_has(diff(&refreshed, "working-tree"), &["+changed"]);
}

#[tokio::test]
async fn completes_a_tracked_preview_once_from_its_token() {
    let repo = Repo::new();
    repo.git(&["checkout", "-q", "-b", "feature/x"]);
    repo.write("feature.txt", "feature\n");
    repo.commit("feature");
    let tracked = repo.preview(json!({ "trackedOnly": true })).await;
    let token = tracked["completionToken"].as_str().unwrap().to_string();
    // An edit after the tracked read shows that the complete read did not diff again.
    repo.write("README.md", "edited\n");
    let complete = repo.preview(json!({ "completionToken": token })).await;
    assert_eq!(complete.get("incomplete"), None);
    assert_eq!(complete["sources"], tracked["sources"]);
    // A used token reads fresh.
    let reused = repo.preview(json!({ "completionToken": token })).await;
    assert_has(diff(&reused, "working-tree"), &["+edited"]);

    repo.write("untracked.txt", "untracked\n");
    let second = repo.preview(json!({ "trackedOnly": true })).await;
    let with_untracked = repo
        .preview(json!({ "completionToken": second["completionToken"] }))
        .await;
    assert_has(diff(&with_untracked, "branch-range"), &["b/untracked.txt"]);
    let fresh = repo.preview(json!({})).await;
    assert_eq!(with_untracked["sources"], fresh["sources"]);

    // A token answers only the request it was made for.
    let third = repo.preview(json!({ "trackedOnly": true })).await;
    let other = repo
        .preview(json!({
            "completionToken": third["completionToken"],
            "ignoreWhitespace": true,
        }))
        .await;
    assert_has(diff(&other, "working-tree"), &["b/untracked.txt"]);
}

#[test]
fn keeps_only_the_newest_tracked_previews() {
    let previews = TrackedPreviews::default();
    let payload = json!({ "cwd": "/p" });
    let input = Input::parse(&payload).unwrap();
    let tracked = |expires_at: Instant| Tracked {
        key: input.key(),
        expires_at,
        repository: Repository {
            root: "/p".into(),
            current_branch: None,
        },
        review: Review {
            base_ref: None,
            merge_base: None,
        },
        dirty: Diff::default(),
        base: Diff::default(),
    };
    let later = Instant::now() + TRACKED_TTL;
    let tokens: Vec<String> = (0..=TRACKED_CAPACITY)
        .map(|_| previews.keep(tracked(later)).unwrap())
        .collect();
    let taken = |token: &str| {
        let payload = json!({ "cwd": "/p", "completionToken": token });
        previews.take(&Input::parse(&payload).unwrap()).is_some()
    };
    assert!(!taken(&tokens[0]), "the oldest is dropped");
    assert!(taken(&tokens[1]));
    assert!(!taken(&tokens[1]), "a token is used once");
    let expired = previews
        .keep(tracked(Instant::now() - Duration::from_millis(1)))
        .unwrap();
    assert!(!taken(&expired));
}

#[tokio::test]
async fn keeps_the_patch_format_clients_parse() {
    let repo = Repo::new();
    for key in [
        "diff.noprefix",
        "diff.mnemonicPrefix",
        "diff.suppressBlankEmpty",
    ] {
        repo.git(&["config", key, "true"]);
    }
    repo.git(&["checkout", "-q", "-b", "feature/noprefix"]);
    repo.write("README.md", "# test\n\ncommitted change\n");
    repo.commit("committed change");
    repo.write("README.md", "# test\n\ndirty change\n");
    repo.write("untracked.txt", "untracked\n");
    let preview = repo.preview(json!({ "baseRef": "main" })).await;
    assert_has(
        diff(&preview, "working-tree"),
        &[
            "diff --git a/README.md b/README.md",
            " # test\n \n-committed change\n+dirty change\n",
            "+++ b/untracked.txt",
        ],
    );
    assert_has(
        diff(&preview, "branch-range"),
        &["diff --git a/README.md b/README.md"],
    );
}

#[tokio::test]
async fn skips_a_nested_repository_with_no_commits() {
    let repo = Repo::new();
    repo.git(&["init", "-q", "scaffold"]);
    let committed = repo.path().join("committed");
    std::fs::create_dir(&committed).unwrap();
    init_with_commit(&committed);
    repo.write("README.md", "# tracked change\n");
    repo.write("untracked.txt", "untracked contents\n");
    let preview = repo.preview(json!({})).await;
    let patch = diff(&preview, "working-tree");
    assert_has(
        patch,
        &[
            "+# tracked change",
            "+untracked contents",
            "diff --git a/committed b/committed",
        ],
    );
    assert!(!patch.contains("scaffold"));
}

#[tokio::test]
async fn keeps_untracked_names_with_pathspec_magic() {
    let repo = Repo::new();
    // Windows has no `:` in file names; `[a]` is a pattern to an unquoted pathspec too.
    let name = if cfg!(windows) {
        "[a]after.ts"
    } else {
        ":(exclude)after.ts"
    };
    repo.write(name, "literal pathspec contents\n");
    repo.write("ordinary.ts", "ordinary contents\n");
    let index = repo.git(&["ls-files", "--stage"]);
    let preview = repo.preview(json!({})).await;
    assert_has(
        diff(&preview, "working-tree"),
        &["+literal pathspec contents", "+ordinary contents"],
    );
    let scoped = repo
        .preview(json!({ "file": file(name, "working-tree") }))
        .await;
    assert_eq!(
        source(&scoped, "working-tree")["files"],
        json!([stat(name, "new", 1, 0)])
    );
    let patch = diff(&scoped, "working-tree");
    assert_has(patch, &["+literal pathspec contents"]);
    assert!(!patch.contains("ordinary.ts"));
    assert_eq!(repo.git(&["ls-files", "--stage"]), index);
}

#[tokio::test]
async fn reviews_untracked_files_outside_the_sparse_cone() {
    let repo = Repo::new();
    repo.write("excluded/tracked.ts", "tracked\n");
    repo.commit("add excluded directory");
    repo.git(&["sparse-checkout", "set", "--cone", "included"]);
    repo.write("excluded/new.ts", "outside the cone\n");
    let preview = repo.preview(json!({})).await;
    assert_eq!(
        source(&preview, "working-tree")["files"],
        json!([stat("excluded/new.ts", "new", 1, 0)])
    );
    assert_has(diff(&preview, "working-tree"), &["+outside the cone"]);
}

#[tokio::test]
async fn detects_an_unstaged_rename_without_touching_a_split_index() {
    let repo = Repo::new();
    repo.write("before.ts", "one\ntwo\nthree\nfour\nfive\n");
    repo.commit("add source file");
    repo.git(&["config", "core.splitIndex", "true"]);
    repo.git(&["config", "splitIndex.sharedIndexExpire", "now"]);
    repo.git(&["update-index", "--split-index"]);
    let state = || {
        let git_dir = repo.path().join(".git");
        let mut shared: Vec<String> = std::fs::read_dir(&git_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("sharedindex."))
            .collect();
        shared.sort();
        (std::fs::read(git_dir.join("index")).unwrap(), shared)
    };
    let before = state();
    std::fs::remove_file(repo.path().join("before.ts")).unwrap();
    repo.write("after.ts", "one\ntwo\nTHREE\nfour\nfive\n");
    let preview = repo.preview(json!({})).await;
    assert_eq!(state(), before);
    let mut renamed = stat("after.ts", "rename-changed", 1, 1);
    renamed["previousPath"] = json!("before.ts");
    let listed = source(&preview, "working-tree");
    assert_eq!(listed["files"], json!([renamed]));
    let patch = diff(&preview, "working-tree");
    assert_has(
        patch,
        &[
            "rename from before.ts",
            "rename to after.ts",
            "-three",
            "+THREE",
        ],
    );
    assert_eq!(patch.matches("diff --git ").count(), 1);
    let scoped = repo
        .preview(json!({ "file": {
            "path": "after.ts",
            "previousPath": "before.ts",
            "sourceKind": "working-tree",
        } }))
        .await;
    assert_eq!(source(&scoped, "working-tree")["files"], listed["files"]);
    assert_eq!(diff(&scoped, "working-tree"), patch);
}

#[tokio::test]
async fn keeps_the_other_untracked_files_when_one_disappears_before_add() {
    let repo = Repo::new();
    repo.write("README.md", "# tracked change\n");
    repo.write("kept.txt", "kept\n");
    let reader = Reader {
        git: "git",
        root: repo.path().to_str().unwrap(),
        diff_args: Vec::new(),
        path_args: Vec::new(),
        patch_limit: PATCH_MAX_BYTES,
    };
    let index = reader
        .temp_index(None, &["gone.txt".to_owned(), "kept.txt".to_owned()])
        .await
        .expect("adds what still exists");
    assert!(index.path.ends_with("index"));

    let preview = repo.preview(json!({ "metadataOnly": true })).await;
    let patch = diff(&preview, "working-tree");
    assert_has(patch, &["+# tracked change", "b/kept.txt"]);
}

#[tokio::test]
async fn keeps_tracked_changes_when_untracked_files_are_too_many() {
    let repo = Repo::new();
    repo.write("README.md", "# tracked change\n");
    std::fs::create_dir(repo.path().join("many")).unwrap();
    for index in 0..=UNTRACKED_MAX_FILES {
        std::fs::write(repo.path().join(format!("many/{index}")), "").unwrap();
    }
    let preview = repo.preview(json!({ "metadataOnly": true })).await;
    let listed = source(&preview, "working-tree");
    assert_eq!(listed.get("patchesDeferred"), None);
    assert_eq!(listed.get("files"), None);
    assert_eq!(listed["truncated"], json!(true));
    assert_has(
        diff(&preview, "working-tree"),
        &["-# test", "+# tracked change"],
    );
}

#[tokio::test]
async fn keeps_a_staged_deletion_whose_file_still_exists() {
    for (staged_copy, expected) in [
        (false, ["deleted file mode", "-remove me"]),
        (true, ["rename from removed.txt", "rename to copy.txt"]),
    ] {
        let repo = Repo::new();
        repo.write("removed.txt", "remove me\n");
        repo.commit("add removable file");
        repo.git(&["rm", "-q", "--cached", "removed.txt"]);
        if staged_copy {
            repo.write("copy.txt", "remove me\n");
            repo.git(&["add", "copy.txt"]);
        }
        let preview = repo.preview(json!({})).await;
        let listed = &source(&preview, "working-tree")["files"][0];
        let single = repo
            .preview(json!({ "sourceKind": "working-tree", "file": {
                "path": listed["path"],
                "previousPath": listed["previousPath"],
                "sourceKind": "working-tree",
            } }))
            .await;
        for patch in [
            diff(&preview, "working-tree"),
            diff(&single, "working-tree"),
        ] {
            assert_has(patch, &expected);
            assert!(!patch.contains("new file mode"), "{patch}");
        }
    }
}

fn set_mtime(path: &Path, nanos: u64) {
    let time = UNIX_EPOCH + Duration::from_nanos(nanos);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_accessed(time)
                .set_modified(time),
        )
        .unwrap();
}

#[tokio::test]
async fn keeps_the_preceding_second_cached() {
    for split in [false, true] {
        let repo = Repo::new();
        repo.write(".gitattributes", "stable.txt filter=probe\n");
        repo.write("stable.txt", "unchanged\n");
        repo.git(&[
            "config",
            "filter.probe.clean",
            "echo read >> .git/filter-runs; cat",
        ]);
        set_mtime(&repo.path().join("stable.txt"), 1_699_999_999_500_000_000);
        repo.commit("cache stable file");
        if split {
            repo.git(&["update-index", "--split-index"]);
        }
        let index = repo.path().join(".git/index");
        set_mtime(&index, 1_700_000_000_000_000_000);
        let read = || {
            let modified = std::fs::metadata(&index).unwrap().modified().unwrap();
            (std::fs::read(&index).unwrap(), modified)
        };
        let before = read();
        repo.write(".git/filter-runs", "");
        repo.write("untracked.txt", "new\n");
        let preview = repo.preview(json!({})).await;
        assert_eq!(
            source(&preview, "working-tree")["files"],
            json!([stat("untracked.txt", "new", 1, 0)])
        );
        let runs = std::fs::read_to_string(repo.path().join(".git/filter-runs")).unwrap();
        assert_eq!(runs, "", "split: {split}");
        assert_eq!(read(), before);
    }
}

#[tokio::test]
async fn keeps_same_size_edits_with_a_racy_index() {
    for (nanos, split) in [
        (1_700_000_000_000_000_000, false),
        (1_700_000_000_999_900_000, false),
        (1_700_000_000_000_000_000, true),
        (1_700_000_000_999_900_000, true),
    ] {
        let repo = Repo::new();
        let tracked = repo.path().join("tracked.txt");
        let index = repo.path().join(".git/index");
        repo.git(&["config", "core.trustctime", "false"]);
        repo.write("tracked.txt", "before\n");
        set_mtime(&tracked, nanos);
        repo.commit("record racy file");
        if split {
            repo.git(&["update-index", "--split-index"]);
        }
        set_mtime(&index, nanos);
        let before = std::fs::read(&index).unwrap();
        repo.write("tracked.txt", "after!\n");
        set_mtime(&tracked, nanos);
        repo.write("untracked.txt", "new\n");
        let preview = repo.preview(json!({})).await;
        assert_eq!(
            source(&preview, "working-tree")["files"],
            json!([
                stat("tracked.txt", "change", 1, 1),
                stat("untracked.txt", "new", 1, 0),
            ]),
            "{nanos} split: {split}"
        );
        assert_has(diff(&preview, "working-tree"), &["-before", "+after!"]);
        assert_eq!(std::fs::read(&index).unwrap(), before);
    }
}

#[tokio::test]
async fn keeps_complete_stats_beyond_the_patch_limit() {
    let repo = Repo::new();
    let large = "a long line of changed content for the diff preview\n".repeat(4000);
    repo.git(&["checkout", "-q", "-b", "feature/large"]);
    repo.write("a-large.txt", &large);
    repo.write("z-last.txt", "last file\n");
    repo.commit("large change");
    repo.write("a-large.txt", large.replace("changed", "updated"));
    repo.write("z-last.txt", "last file updated\n");
    repo.write("untracked.txt", &large);
    let preview = repo.preview(json!({ "baseRef": "main" })).await;
    assert!(!diff(&preview, "branch-range").contains("z-last.txt"));
    assert_eq!(
        source(&preview, "branch-range")["files"],
        json!([
            stat("a-large.txt", "new", 4000, 0),
            stat("untracked.txt", "new", 4000, 0),
            stat("z-last.txt", "new", 1, 0),
        ])
    );
    assert_eq!(
        source(&preview, "working-tree")["files"],
        json!([
            stat("a-large.txt", "change", 4000, 4000),
            stat("untracked.txt", "new", 4000, 0),
            stat("z-last.txt", "change", 1, 1),
        ])
    );
    for (kind, other) in [
        ("branch-range", "working-tree"),
        ("working-tree", "branch-range"),
    ] {
        let listed = source(&preview, kind);
        assert_eq!(listed["truncated"], json!(true));
        assert_eq!(diff(&preview, kind).len(), PATCH_MAX_BYTES);
        let selected = repo
            .preview(json!({ "baseRef": "main", "sourceKind": kind }))
            .await;
        // The other source's reads differ; a working-tree request resolves no merge base.
        assert_eq!(selected["sources"], json!([listed]));
        let metadata = repo
            .preview(json!({ "baseRef": "main", "sourceKind": kind, "metadataOnly": true }))
            .await;
        let deferred = source(&metadata, kind);
        assert_eq!(deferred["files"], listed["files"]);
        assert_eq!(deferred["patchesDeferred"], json!(true));
        assert_eq!(deferred["truncated"], json!(false));
        assert_eq!(deferred["diff"], json!(""));
        for listed in listed["files"].as_array().unwrap() {
            let path = listed["path"].as_str().unwrap();
            let one = repo
                .preview(json!({ "baseRef": "main", "file": file(path, kind) }))
                .await;
            let patch = source(&one, kind);
            assert_eq!(patch["truncated"], json!(false));
            assert_eq!(patch["files"], json!([listed]));
            assert_has(diff(&one, kind), &[&format!("b/{path}")]);
            assert_eq!(diff(&one, other), "");
        }
    }
}

#[tokio::test]
async fn keeps_renames_unusual_paths_modes_and_binary_stats() {
    let repo = Repo::new();
    repo.write("mode-only.sh", "echo unchanged\n");
    repo.write("removed.txt", "removed\n");
    repo.commit("add executable candidate");
    repo.git(&["checkout", "-q", "-b", "feature/paths"]);
    repo.git(&["mv", "README.md", "renamed.md"]);
    repo.git(&["rm", "-q", "removed.txt"]);
    repo.write("[literal].txt", "literal\n");
    repo.write(" leading.txt", "whitespace path\n");
    repo.write("l.txt", "other\n");
    repo.write("binary.dat", "binary\0data");
    if !cfg!(windows) {
        repo.write("tab\tand\nnewline.txt", "unusual path\n");
    }
    repo.git(&["add", "."]);
    repo.git(&["update-index", "--chmod=+x", "mode-only.sh"]);
    repo.git(&["commit", "-q", "-m", "rename and add files"]);
    if !cfg!(windows) {
        // The work tree is diffed, so its mode must match where git trusts it.
        repo.git(&["checkout", "-q", "HEAD", "--", "mode-only.sh"]);
        repo.git(&["reset", "-q", "--hard"]);
    }
    let preview = repo.preview(json!({ "baseRef": "main" })).await;
    let branch = source(&preview, "branch-range");
    let files = branch["files"].as_array().unwrap();
    let mut renamed = stat("renamed.md", "rename-pure", 0, 0);
    renamed["previousPath"] = json!("README.md");
    let mut expected = vec![
        renamed,
        stat("removed.txt", "deleted", 0, 1),
        stat("mode-only.sh", "change", 0, 0),
        stat("binary.dat", "new", 0, 0),
    ];
    if !cfg!(windows) {
        expected.push(stat("tab\tand\nnewline.txt", "new", 1, 0));
    }
    for expected in expected {
        assert!(files.contains(&expected), "{expected} in {files:?}");
    }
    assert_has(
        diff(&preview, "branch-range"),
        &["rename from README.md", "rename to renamed.md"],
    );
    for path in [
        "renamed.md",
        "[literal].txt",
        " leading.txt",
        "mode-only.sh",
    ] {
        let listed = files.iter().find(|file| file["path"] == path).unwrap();
        let scoped = repo
            .preview(json!({
                "baseRef": "main",
                "mergeBase": branch["mergeBase"],
                "file": {
                    "path": path,
                    "previousPath": listed["previousPath"],
                    "sourceKind": "branch-range",
                },
            }))
            .await;
        assert_eq!(source(&scoped, "branch-range")["files"], json!([listed]));
        let patch = diff(&scoped, "branch-range");
        assert!(!patch.contains("b/l.txt"));
        if path == "mode-only.sh" {
            assert_has(patch, &["old mode 100644", "new mode 100755"]);
        }
    }
}

#[tokio::test]
async fn reports_changes_before_the_first_commit() {
    let repo = Repo::bare_folder();
    repo.git(&["init", "-q", "-b", "main"]);
    configure(repo.path());
    repo.write("staged.txt", "staged\n");
    repo.git(&["add", "staged.txt"]);
    repo.write("untracked.txt", "untracked\n");
    let preview = repo.preview(json!({})).await;
    let untracked = stat("untracked.txt", "new", 1, 0);
    assert_eq!(
        source(&preview, "working-tree")["files"],
        json!([stat("staged.txt", "new", 1, 0), untracked])
    );
    assert_has(
        diff(&preview, "working-tree"),
        &["b/staged.txt", "b/untracked.txt"],
    );
    let single = repo
        .preview(json!({
            "sourceKind": "working-tree",
            "file": file("untracked.txt", "working-tree"),
        }))
        .await;
    assert_eq!(source(&single, "working-tree")["files"], json!([untracked]));

    // The remote's branch has no common commit with an unborn HEAD.
    let upstream = Repo::new();
    repo.git(&["remote", "add", "origin", upstream.path().to_str().unwrap()]);
    repo.git(&["fetch", "-q", "origin"]);
    let preview = repo.preview(json!({})).await;
    let changes = source(&preview, "branch-range");
    assert_eq!(changes["baseRef"], Value::Null);
    assert_eq!(changes["files"], source(&preview, "working-tree")["files"]);
}

#[tokio::test]
async fn combines_commits_edits_and_untracked_files() {
    let repo = Repo::new();
    repo.git(&["checkout", "-q", "-b", "feature/combined"]);
    repo.write("README.md", "# test\ncommitted\n");
    repo.commit("commit edit");
    let clean = repo.preview(json!({ "baseRef": "main" })).await;
    assert_eq!(source(&clean, "working-tree")["files"], json!([]));
    assert_eq!(
        source(&clean, "branch-range")["files"],
        json!([stat("README.md", "change", 1, 0)])
    );
    repo.write("README.md", "# test\ncommitted\ndirty\n");
    repo.write("new.txt", "new\n");
    let dirty = repo.preview(json!({ "baseRef": "main" })).await;
    let added = stat("new.txt", "new", 1, 0);
    let changes = source(&dirty, "branch-range");
    assert_eq!(
        changes["files"],
        json!([stat("README.md", "change", 2, 0), added])
    );
    assert_eq!(changes["title"], json!("Changes vs main"));
    assert_eq!(changes["headRef"], json!("feature/combined"));
    let patch = diff(&dirty, "branch-range");
    assert_eq!(patch.matches("diff --git a/README.md ").count(), 1);
    assert_has(patch, &["+dirty"]);
    assert_eq!(
        source(&dirty, "working-tree")["files"],
        json!([stat("README.md", "change", 1, 0), added])
    );
}

fn bare_remote() -> TempDir {
    let remote = tempfile::tempdir().unwrap();
    git_in(remote.path(), &["init", "-q", "--bare"]);
    remote
}

#[tokio::test]
async fn compares_the_default_branch_with_its_remote_copy() {
    let repo = Repo::new();
    repo.write("unpushed.txt", "unpushed\n");
    repo.commit("unpushed");
    let local = repo.preview(json!({})).await;
    let changes = source(&local, "branch-range");
    assert_eq!(changes["baseRef"], Value::Null);
    assert_eq!(changes["title"], json!("Changes"));
    assert_eq!(changes["files"], json!([]));

    let remote = bare_remote();
    repo.git(&["remote", "add", "origin", remote.path().to_str().unwrap()]);
    repo.git(&["push", "-q", "origin", "HEAD~1:refs/heads/main"]);
    repo.git(&["fetch", "-q", "origin"]);
    let preview = repo.preview(json!({})).await;
    let changes = source(&preview, "branch-range");
    assert_eq!(changes["baseRef"], json!("origin/main"));
    assert_eq!(changes["files"], json!([stat("unpushed.txt", "new", 1, 0)]));
}

#[tokio::test]
async fn honors_configured_and_tracked_remote_bases() {
    let repo = Repo::new();
    let (fork, upstream) = (bare_remote(), bare_remote());
    let upstream_path = upstream.path().to_str().unwrap();
    repo.git(&["remote", "add", "origin", fork.path().to_str().unwrap()]);
    repo.git(&["remote", "add", "upstream", upstream_path]);
    repo.git(&["remote", "add", "canonical/team", upstream_path]);
    repo.git(&["push", "-q", "origin", "main"]);
    repo.write("upstream.txt", "unrelated upstream work\n");
    repo.commit("upstream work");
    repo.git(&["push", "-q", "-u", "upstream", "main"]);
    repo.git(&["fetch", "-q", "canonical/team"]);
    repo.git(&["branch", "release/v2"]);
    repo.git(&["checkout", "-q", "-b", "feature/base"]);
    repo.write("feature.txt", "intended branch change\n");
    repo.commit("feature work");
    let feature = json!([stat("feature.txt", "new", 1, 0)]);
    for base_ref in ["upstream/main", "canonical/team/main", "release/v2"] {
        repo.git(&["config", "branch.feature/base.gh-merge-base", base_ref]);
        let preview = repo.preview(json!({})).await;
        let changes = source(&preview, "branch-range");
        assert_eq!(changes["baseRef"], json!(base_ref));
        assert_eq!(changes["files"], feature);
    }
    // A plain recorded base compares with the remote that base branch tracks.
    repo.git(&["config", "branch.feature/base.t3-merge-base", "main"]);
    let preview = repo.preview(json!({})).await;
    let changes = source(&preview, "branch-range");
    assert_eq!(changes["baseRef"], json!("upstream/main"));
    assert_eq!(changes["files"], feature);

    let full = "refs/remotes/upstream/main";
    repo.git(&["config", "branch.feature/base.t3-merge-base", full]);
    repo.write("upstream.txt", "feature edits upstream file\n");
    for shadow in ["refs/heads/upstream/main", "refs/tags/upstream/main"] {
        repo.git(&["update-ref", shadow, "HEAD~2"]);
        let preview = repo.preview(json!({})).await;
        let changes = source(&preview, "branch-range");
        assert_eq!(changes["baseRef"], json!(full));
        assert_eq!(
            changes["files"],
            json!([
                stat("feature.txt", "new", 1, 0),
                stat("upstream.txt", "change", 1, 1),
            ])
        );
        repo.git(&["update-ref", "-d", shadow]);
    }
}

#[tokio::test]
async fn prefers_the_upstream_of_the_default_branch_over_the_fork() {
    let repo = Repo::new();
    let (fork, upstream) = (bare_remote(), bare_remote());
    repo.git(&["remote", "add", "origin", fork.path().to_str().unwrap()]);
    repo.git(&[
        "remote",
        "add",
        "upstream",
        upstream.path().to_str().unwrap(),
    ]);
    repo.git(&["push", "-q", "origin", "main"]);
    repo.write("ahead.txt", "1\n2\n3\n");
    repo.commit("canonical moves ahead");
    repo.git(&["push", "-q", "-u", "upstream", "main"]);
    let preview = repo.preview(json!({})).await;
    let changes = source(&preview, "branch-range");
    assert_eq!(changes["baseRef"], json!("upstream/main"));
    assert_eq!(changes["files"], json!([]));
    repo.git(&["branch", "--unset-upstream", "main"]);
    let preview = repo.preview(json!({})).await;
    let changes = source(&preview, "branch-range");
    assert_eq!(changes["baseRef"], json!("origin/main"));
    assert_eq!(changes["files"], json!([stat("ahead.txt", "new", 3, 0)]));
}

#[tokio::test]
async fn keeps_local_bases_when_tags_share_their_names() {
    let repo = Repo::new();
    for tag in ["refs/tags/main", "refs/tags/release/v2"] {
        repo.git(&["update-ref", tag, "HEAD"]);
    }
    repo.write("README.md", "# test\nbase work\n");
    repo.commit("base work");
    repo.git(&["branch", "release/v2", "HEAD"]);
    repo.git(&["checkout", "-q", "-b", "feature/local-base", "HEAD"]);
    repo.write("README.md", "# test\nbase work\nfeature work\n");
    repo.commit("feature work");
    for configured in [None, Some("main"), Some("release/v2")] {
        if let Some(base) = configured {
            repo.git(&["config", "branch.feature/local-base.gh-merge-base", base]);
        }
        let base_ref = configured.unwrap_or("main");
        let preview = repo.preview(json!({})).await;
        let changes = source(&preview, "branch-range");
        assert_eq!(changes["baseRef"], json!(base_ref));
        assert_eq!(changes["files"], json!([stat("README.md", "change", 1, 0)]));
        let scoped = repo
            .preview(json!({ "baseRef": base_ref, "file": file("README.md", "branch-range") }))
            .await;
        let scoped = source(&scoped, "branch-range");
        assert_eq!(scoped["files"], changes["files"]);
        assert_eq!(scoped["diff"], changes["diff"]);
    }
}

#[tokio::test]
async fn accepts_an_explicit_base_on_a_detached_head() {
    let repo = Repo::new();
    repo.git(&["checkout", "-q", "--detach"]);
    repo.write("detached.txt", "detached\n");
    repo.commit("detached work");
    let explicit = repo.preview(json!({ "baseRef": "main" })).await;
    let changes = source(&explicit, "branch-range");
    assert_eq!(changes["files"], json!([stat("detached.txt", "new", 1, 0)]));
    assert_eq!(changes["headRef"], json!("HEAD"));
    let implicit = repo.preview(json!({})).await;
    assert_eq!(source(&implicit, "branch-range")["files"], json!([]));
    let bad = repo.try_at(repo.path(), json!({ "baseRef": "missing-base" }));
    assert_eq!(bad.await, None);
}

#[tokio::test]
async fn does_not_show_newer_base_commits_as_deletions() {
    let repo = Repo::new();
    repo.git(&["checkout", "-q", "-b", "feature/rebased"]);
    repo.write("feature.txt", "feature\n");
    repo.commit("feature work");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("upstream.txt", "upstream\n");
    repo.commit("base moves");
    repo.git(&["checkout", "-q", "feature/rebased"]);
    for rebase in [false, true] {
        if rebase {
            repo.git(&["rebase", "-q", "main"]);
        }
        let preview = repo.preview(json!({ "baseRef": "main" })).await;
        assert_eq!(
            source(&preview, "branch-range")["files"],
            json!([stat("feature.txt", "new", 1, 0)])
        );
    }
}

#[tokio::test]
async fn reads_the_branch_and_merge_base_of_each_request() {
    let repo = Repo::new();
    repo.write("new.txt", "new\n");
    repo.git(&["tag", "outside-checkout"]);
    repo.git(&["checkout", "-q", "-b", "outside-checkout"]);
    let preview = repo.preview(json!({})).await;
    let changes = source(&preview, "branch-range");
    assert_eq!(changes["headRef"], json!("outside-checkout"));
    let scoped = repo
        .preview(json!({
            "mergeBase": changes["mergeBase"],
            "file": file("new.txt", "branch-range"),
        }))
        .await;
    let scoped = source(&scoped, "branch-range");
    assert_eq!(scoped["files"], json!([stat("new.txt", "new", 1, 0)]));
    assert_eq!(scoped["headRef"], json!("HEAD"));
}

#[tokio::test]
async fn diffs_without_minimizing() {
    let repo = Repo::new();
    repo.git(&["config", "diff.algorithm", "myers"]);
    let lines = |shift: u32| -> String {
        (0..2000u32)
            .map(|index| format!("{}\n", (index ^ (index >> shift)) % 16))
            .collect()
    };
    repo.write("repeated.txt", lines(3));
    repo.commit("repeated lines");
    repo.git(&["checkout", "-q", "-b", "feature/totals"]);
    repo.write("repeated.txt", lines(5));
    let default = repo.git(&["diff", "--numstat", "HEAD", "--"]);
    assert_ne!(
        default,
        repo.git(&["diff", "--minimal", "--numstat", "HEAD", "--"])
    );
    let mut counts = default.split('\t').map(|count| count.parse().unwrap_or(0));
    let (additions, deletions) = (counts.next().unwrap(), counts.next().unwrap());
    let patch = repo.git(&[
        "diff",
        "--patch",
        "--no-color",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "HEAD",
        "--",
    ]);
    let preview = repo.preview(json!({})).await;
    for kind in ["working-tree", "branch-range"] {
        assert_eq!(
            source(&preview, kind)["files"],
            json!([stat("repeated.txt", "change", additions, deletions)])
        );
        assert_eq!(diff(&preview, kind).trim(), patch);
    }
}

fn write_oversized(path: &Path) {
    // Sparse where the file system allows it.
    std::fs::File::create(path)
        .unwrap()
        .set_len(257 * 1024 * 1024)
        .unwrap();
}

#[tokio::test]
async fn leaves_an_oversized_untracked_file_out() {
    let repo = Repo::new();
    repo.write("README.md", "# tracked change\n");
    repo.write("ordinary.txt", "new\n");
    write_oversized(&repo.path().join("large.data"));
    let preview = repo.preview(json!({ "metadataOnly": true })).await;
    let listed = source(&preview, "working-tree");
    assert_eq!(listed.get("files"), None);
    assert_eq!(listed.get("patchesDeferred"), None);
    assert_eq!(listed["truncated"], json!(true));
    let patch = diff(&preview, "working-tree");
    assert_has(patch, &["+# tracked change", "b/ordinary.txt"]);
    assert!(!patch.contains("large.data"));
}

#[tokio::test]
async fn does_not_count_an_oversized_copy_of_a_removed_file() {
    let repo = Repo::new();
    repo.write("asset.data", "old\n");
    repo.commit("add asset");
    repo.git(&["rm", "-q", "--cached", "asset.data"]);
    write_oversized(&repo.path().join("asset.data"));
    repo.write("ordinary.txt", "new\n");
    let preview = repo.preview(json!({ "metadataOnly": true })).await;
    assert_eq!(
        source(&preview, "working-tree")["files"],
        json!([
            stat("asset.data", "deleted", 0, 1),
            stat("ordinary.txt", "new", 1, 0),
        ])
    );
}

#[test]
fn cuts_subjects_as_javascript_does() {
    assert_eq!(utf16_prefix("abc", 2), Some("ab"));
    assert_eq!(utf16_prefix("ab", 2), Some("ab"));
    assert_eq!(utf16_prefix("a\u{1f600}", 2), None);
    assert_eq!(utf16_prefix("\u{1f600}b", 2), Some("\u{1f600}"));
    assert_eq!(js_trim("\u{feff} a\u{85} "), "a\u{85}");
}

#[tokio::test]
async fn answers_like_node_in_the_recorded_cases() {
    let golden = |name: &str| {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/golden/review.getDiffPreview")
                .join(name),
        )
        .unwrap()
    };
    let repo = Repo::bare_folder();
    let steps: Value = serde_json::from_str(&golden("steps.json")).unwrap();
    for step in steps.as_array().unwrap() {
        if let Some(file) = step.get("write") {
            repo.write(file[0].as_str().unwrap(), file[1].as_str().unwrap());
            continue;
        }
        let args: Vec<&str> = step["git"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        let status = git_command(repo.path(), &args)
            .env("GIT_AUTHOR_DATE", "2026-01-02T03:04:05Z")
            .env("GIT_COMMITTER_DATE", "2026-01-02T03:04:05Z")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
    let recorded = golden("node.ndjson");
    assert_eq!(recorded.lines().count(), 8);
    for line in recorded.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let mut answer = repo.preview(case["payload"].clone()).await;
        let mut expected = case["exit"]["ok"].clone();
        expected["cwd"] = json!(repo.path().to_str().unwrap());
        assert!(answer["generatedAt"].is_string());
        for value in [&mut answer, &mut expected] {
            value["generatedAt"] = Value::Null;
        }
        assert_eq!(answer, expected, "{}", case["name"]);
    }
}
