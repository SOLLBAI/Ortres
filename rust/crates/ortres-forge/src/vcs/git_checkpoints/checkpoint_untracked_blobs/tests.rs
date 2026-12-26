#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::*;
use std::process::Command;

fn expect<T>(value: Option<T>) -> T {
    match value {
        Some(value) => value,
        None => panic!("expected Some"),
    }
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(future)
}

#[test]
fn constants_match_the_typescript_values() {
    assert_eq!(
        CONVERSION_ATTRIBUTES,
        &[
            "text",
            "eol",
            "crlf",
            "ident",
            "working-tree-encoding",
            "filter",
        ]
    );
    assert_eq!(MAX_BLOBS, 20_000);
    assert_eq!(MIN_TOTAL_BYTES, 16u64 * 1024 * 1024);
    assert_eq!(MIN_STAGING_MS, 100);
    assert_eq!(SETTLED_MS, 3_000);
    assert_eq!(MAX_WORKSPACES, 64);
    assert_eq!(LIST_MAX_OUTPUT_BYTES, 16 * 1024 * 1024);
    assert_eq!(NOTHING.reused, Vec::new());
    assert_eq!(NOTHING.before, None);
}

#[test]
fn lstat_all_keeps_missing_entries_as_none_and_formats_stats() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_string_lossy().into_owned();
    let file = dir.path().join("a.txt");
    std::fs::write(&file, b"abc").expect("write");
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).expect("mkdir");
    let stats = expect(block_on(lstat_all(
        &root,
        vec![
            "a.txt".to_string(),
            "missing".to_string(),
            "sub".to_string(),
        ],
    )));
    assert_eq!(stats.len(), 3);
    let file_stat = stats[0].as_ref().expect("file stat");
    assert_eq!(file_stat.size, 3);
    assert!(file_stat.regular);
    assert_eq!(file_stat.stat.split(':').count(), 6);
    assert!(stats[1].is_none());
    let dir_stat = stats[2].as_ref().expect("dir stat");
    assert!(!dir_stat.regular);
}

fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git");
    assert!(
        output.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git_in(dir.path(), &["init", "-q"]);
    git_in(dir.path(), &["config", "user.email", "a@b.c"]);
    git_in(dir.path(), &["config", "user.name", "Test"]);
    dir
}

fn full_env(cwd: &std::path::Path, index: &std::path::Path) -> Vec<(String, String)> {
    vec![
        (
            "GIT_INDEX_FILE".to_string(),
            index.to_string_lossy().into_owned(),
        ),
        ("GIT_AUTHOR_NAME".to_string(), "Test".to_string()),
        ("GIT_AUTHOR_EMAIL".to_string(), "a@b.c".to_string()),
        ("GIT_COMMITTER_NAME".to_string(), "Test".to_string()),
        ("GIT_COMMITTER_EMAIL".to_string(), "a@b.c".to_string()),
        ("LC_ALL".to_string(), "C".to_string()),
        ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
        ("HOME".to_string(), cwd.to_string_lossy().into_owned()),
    ]
}

#[test]
fn reuse_without_snapshot_is_nothing_and_removes_none() {
    let service = GitCheckpoints::new("git");
    let result = block_on(service.untracked_blobs.reuse(
        &service,
        ReuseInput {
            cwd: "no-such-cwd",
            top_level: "no-such-top",
            head: "0000000",
            env: &[],
        },
    ));
    assert_eq!(result, NOTHING);
    assert!(service.untracked_blobs.snapshots().is_empty());
}

#[test]
fn remember_with_fast_staging_and_nothing_reused_keeps_no_snapshot() {
    let service = GitCheckpoints::new("git");
    block_on(service.untracked_blobs.remember(
        &service,
        RememberInput {
            cwd: "cwd",
            top_level: "top",
            head: "head",
            tree: "tree",
            env: &[],
            started_at: 0,
            staging_ms: MIN_STAGING_MS - 1,
            reused: &[],
            before: None,
        },
    ));
    assert!(service.untracked_blobs.snapshots().is_empty());
}

#[test]
fn read_attributes_returns_empty_for_no_paths() {
    let service = GitCheckpoints::new("git");
    let attributes = block_on(read_attributes(&service, "top", &[], &[]));
    assert_eq!(expect(attributes), Vec::<Option<String>>::new());
}

#[test]
fn read_config_returns_exit_code_and_stdout() {
    let dir = repo();
    let service = GitCheckpoints::new("git");
    let config = expect(block_on(read_config(
        &service,
        &dir.path().to_string_lossy(),
    )));
    assert!(config.starts_with("0\0"));
    git_in(dir.path(), &["config", "core.autocrlf", "false"]);
    let config = expect(block_on(read_config(
        &service,
        &dir.path().to_string_lossy(),
    )));
    assert!(config.contains("core.autocrlf"));
}

#[test]
fn reuse_removes_snapshot_on_top_level_mismatch() {
    let service = GitCheckpoints::new("git");
    let blob = UntrackedBlob {
        path: "a.txt".to_string(),
        mode: "100644".to_string(),
        oid: "abc".to_string(),
        size: 3,
        stat: "s".to_string(),
        attributes: "a".to_string(),
    };
    service.untracked_blobs.snapshots().insert(
        "cwd".to_string(),
        Snapshot {
            top_level: "top".to_string(),
            head: "h".to_string(),
            config: "0\0".to_string(),
            blobs: vec![blob],
            pending: Vec::new(),
        },
    );
    let result = block_on(service.untracked_blobs.reuse(
        &service,
        ReuseInput {
            cwd: "cwd",
            top_level: "other",
            head: "h",
            env: &[],
        },
    ));
    assert_eq!(result, NOTHING);
    assert!(service.untracked_blobs.snapshots().is_empty());
}

#[test]
fn reuse_with_empty_paths_is_nothing() {
    let dir = repo();
    let root = dir.path().to_string_lossy().into_owned();
    let index = dir.path().join("none-index");
    let env = full_env(dir.path(), &index);
    let service = GitCheckpoints::new("git");
    service.untracked_blobs.snapshots().insert(
        root.clone(),
        Snapshot {
            top_level: root.clone(),
            head: "h".to_string(),
            config: "0\0".to_string(),
            blobs: Vec::new(),
            pending: Vec::new(),
        },
    );
    let result = block_on(service.untracked_blobs.reuse(
        &service,
        ReuseInput {
            cwd: &root,
            top_level: &root,
            head: "h",
            env: &env,
        },
    ));
    assert_eq!(result, NOTHING);
}

#[test]
fn read_attributes_decodes_records_in_input_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    git_in(dir.path(), &["init", "-q"]);
    let root = dir.path().to_string_lossy().into_owned();
    std::fs::write(dir.path().join(".gitattributes"), "a.txt text\n").expect("attrs");
    std::fs::write(dir.path().join("a.txt"), "a\n").expect("a");
    let service = GitCheckpoints::new("git");
    let env = vec![("GIT_INDEX_FILE".to_string(), "none".to_string())];
    let attributes = expect(block_on(read_attributes(
        &service,
        &root,
        &env,
        &["a.txt".to_string()],
    )));
    let value = attributes[0].as_ref().expect("attributes");
    assert!(value.ends_with("\0unspecified"));
    assert_eq!(value.split('\0').count(), CONVERSION_ATTRIBUTES.len());
}

#[test]
fn changing_attribute_directories_marks_missing_parents_as_changing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_string_lossy().into_owned();
    let paths = vec!["dir/file.txt".to_string()];
    let settled_ns = i128::from(i64::MAX) * 1_000_000;
    let changing = expect(block_on(changing_attribute_directories(
        &root, &paths, settled_ns,
    )));
    assert!(!changing(""));
    assert!(changing("dir/file.txt"));
    assert!(!changing("other/file.txt"));
}

fn head_oid(dir: &std::path::Path) -> String {
    git_in(dir, &["rev-parse", "HEAD"]).trim().to_string()
}

fn now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_millis(),
    )
    .expect("ms")
}

fn write_sparse(path: &std::path::Path, size: u64) {
    let file = std::fs::File::create(path).expect("create");
    file.set_len(size).expect("set_len");
}

fn single_file_oid(dir: &std::path::Path, path: &str) -> (String, String) {
    let listing = git_in(dir, &["ls-files", "-s", "--", path]);
    let line = listing.trim();
    let mut fields = line.split_whitespace();
    let mode = fields.next().expect("mode").to_string();
    let oid = fields.next().expect("oid").to_string();
    (mode, oid)
}

#[test]
fn remember_then_reuse_reuses_unchanged_untracked_blob() {
    let dir = repo();
    let root = dir.path().to_string_lossy().into_owned();
    git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    let head = head_oid(dir.path());
    write_sparse(&dir.path().join("big.bin"), MIN_TOTAL_BYTES + 1);
    git_in(dir.path(), &["add", "-A", "--", "."]);
    let tree = git_in(dir.path(), &["write-tree"]).trim().to_string();
    let env = vec![("GIT_INDEX_FILE".to_string(), "none-index".to_string())];
    let service = GitCheckpoints::new("git");
    let config = expect(block_on(read_config(&service, &root)));
    let attributes = expect(block_on(read_attributes(
        &service,
        &root,
        &env,
        &["big.bin".to_string()],
    )));
    let before = ConversionState {
        config,
        attributes: HashMap::from([("big.bin".to_string(), attributes[0].clone())]),
    };
    block_on(service.untracked_blobs.remember(
        &service,
        RememberInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            tree: &tree,
            env: &env,
            started_at: now_ms() + SETTLED_MS + 1_000,
            staging_ms: MIN_STAGING_MS + 1,
            reused: &[],
            before: Some(&before),
        },
    ));
    let snapshot = service
        .untracked_blobs
        .snapshots()
        .get(&root)
        .cloned()
        .expect("snapshot");
    assert_eq!(snapshot.blobs.len(), 1);
    assert_eq!(snapshot.blobs[0].path, "big.bin");
    assert_eq!(snapshot.blobs[0].mode, "100644");
    assert!(snapshot.blobs[0].attributes.ends_with("\0unspecified"));
    assert!(snapshot.pending.is_empty());

    let index_file = dir.path().join("scratch-index");
    let status = Command::new("git")
        .args(["read-tree", "HEAD"])
        .current_dir(dir.path())
        .env("GIT_INDEX_FILE", &index_file)
        .status()
        .expect("read-tree");
    assert!(status.success());
    let reuse_env = vec![(
        "GIT_INDEX_FILE".to_string(),
        index_file.to_string_lossy().into_owned(),
    )];
    let result = block_on(service.untracked_blobs.reuse(
        &service,
        ReuseInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            env: &reuse_env,
        },
    ));
    assert_eq!(result.reused.len(), 1);
    assert_eq!(result.reused[0].path, "big.bin");
    assert!(result.before.is_some());
    assert!(service.untracked_blobs.snapshots().is_empty());
}

#[test]
fn remember_ignores_deleted_gitattributes() {
    let dir = repo();
    let root = dir.path().to_string_lossy().into_owned();
    std::fs::write(dir.path().join(".gitattributes"), "*.txt text\n").expect("attrs");
    git_in(dir.path(), &["add", "-A", "--", "."]);
    git_in(dir.path(), &["commit", "-q", "-m", "base"]);
    let head = head_oid(dir.path());
    git_in(dir.path(), &["rm", "-q", ".gitattributes"]);
    let tree = git_in(dir.path(), &["write-tree"]).trim().to_string();
    let service = GitCheckpoints::new("git");
    block_on(service.untracked_blobs.remember(
        &service,
        RememberInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            tree: &tree,
            env: &[],
            started_at: now_ms(),
            staging_ms: MIN_STAGING_MS + 1,
            reused: &[],
            before: None,
        },
    ));
    assert!(service.untracked_blobs.snapshots().is_empty());
}

#[test]
fn remember_ignores_files_below_total_size_threshold() {
    let dir = repo();
    let root = dir.path().to_string_lossy().into_owned();
    git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    let head = head_oid(dir.path());
    std::fs::write(dir.path().join("small.txt"), "small\n").expect("small");
    git_in(dir.path(), &["add", "-A", "--", "."]);
    let tree = git_in(dir.path(), &["write-tree"]).trim().to_string();
    let service = GitCheckpoints::new("git");
    block_on(service.untracked_blobs.remember(
        &service,
        RememberInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            tree: &tree,
            env: &[],
            started_at: now_ms() + SETTLED_MS + 1_000,
            staging_ms: MIN_STAGING_MS + 1,
            reused: &[],
            before: None,
        },
    ));
    assert!(service.untracked_blobs.snapshots().is_empty());
}

#[test]
fn remember_stops_when_config_names_a_filter_driver() {
    let dir = repo();
    let root = dir.path().to_string_lossy().into_owned();
    git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    let head = head_oid(dir.path());
    std::fs::write(dir.path().join("small.txt"), "small\n").expect("small");
    git_in(dir.path(), &["add", "-A", "--", "."]);
    let tree = git_in(dir.path(), &["write-tree"]).trim().to_string();
    let (mode, oid) = single_file_oid(dir.path(), "small.txt");
    git_in(dir.path(), &["config", "filter.unspecified.clean", "cat"]);
    let reused = vec![UntrackedBlob {
        path: "small.txt".to_string(),
        mode,
        oid,
        size: MIN_TOTAL_BYTES,
        stat: String::new(),
        attributes: String::new(),
    }];
    let service = GitCheckpoints::new("git");
    block_on(service.untracked_blobs.remember(
        &service,
        RememberInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            tree: &tree,
            env: &[],
            started_at: now_ms() + SETTLED_MS + 1_000,
            staging_ms: MIN_STAGING_MS + 1,
            reused: &reused,
            before: None,
        },
    ));
    assert!(service.untracked_blobs.snapshots().is_empty());
}

#[test]
fn remember_keeps_reused_blob_whose_oid_and_mode_did_not_change() {
    let dir = repo();
    let root = dir.path().to_string_lossy().into_owned();
    git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    let head = head_oid(dir.path());
    std::fs::write(dir.path().join("small.txt"), "small\n").expect("small");
    git_in(dir.path(), &["add", "-A", "--", "."]);
    let tree = git_in(dir.path(), &["write-tree"]).trim().to_string();
    let (mode, oid) = single_file_oid(dir.path(), "small.txt");
    let blob = UntrackedBlob {
        path: "small.txt".to_string(),
        mode,
        oid,
        size: MIN_TOTAL_BYTES,
        stat: "kept-stat".to_string(),
        attributes: "kept-attributes".to_string(),
    };
    let service = GitCheckpoints::new("git");
    let config = expect(block_on(read_config(&service, &root)));
    let before = ConversionState {
        config,
        attributes: HashMap::new(),
    };
    let reused = vec![blob.clone()];
    block_on(service.untracked_blobs.remember(
        &service,
        RememberInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            tree: &tree,
            env: &[],
            started_at: now_ms() + SETTLED_MS + 1_000,
            staging_ms: MIN_STAGING_MS + 1,
            reused: &reused,
            before: Some(&before),
        },
    ));
    let snapshot = service
        .untracked_blobs
        .snapshots()
        .get(&root)
        .cloned()
        .expect("snapshot");
    assert_eq!(snapshot.blobs, vec![blob]);
    assert!(snapshot.pending.is_empty());
}

#[test]
fn reuse_returns_before_when_config_changed() {
    let dir = repo();
    let root = dir.path().to_string_lossy().into_owned();
    git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    let head = head_oid(dir.path());
    std::fs::write(dir.path().join("u.txt"), "hello").expect("u");
    let oid = git_in(dir.path(), &["hash-object", "-w", "u.txt"])
        .trim()
        .to_string();
    let stats = expect(block_on(lstat_all(&root, vec!["u.txt".to_string()])));
    let stat = stats[0].as_ref().expect("stat").stat.clone();
    let blob = UntrackedBlob {
        path: "u.txt".to_string(),
        mode: "100644".to_string(),
        oid,
        size: 5,
        stat,
        attributes: "old-attributes".to_string(),
    };
    let service = GitCheckpoints::new("git");
    service.untracked_blobs.snapshots().insert(
        root.clone(),
        Snapshot {
            top_level: root.clone(),
            head: head.clone(),
            config: "999\0old-config".to_string(),
            blobs: vec![blob],
            pending: Vec::new(),
        },
    );
    let env = vec![("GIT_INDEX_FILE".to_string(), "none-index".to_string())];
    let result = block_on(service.untracked_blobs.reuse(
        &service,
        ReuseInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            env: &env,
        },
    ));
    assert!(result.reused.is_empty());
    let before = result.before.expect("before");
    assert_ne!(before.config, "999\0old-config");
    assert_eq!(before.attributes.len(), 1);
}

#[test]
fn reuse_drops_blobs_below_a_path_head_now_tracks() {
    let dir = repo();
    let root = dir.path().to_string_lossy().into_owned();
    git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "one"]);
    let old_head = head_oid(dir.path());
    std::fs::write(dir.path().join("later.txt"), "later\n").expect("later");
    git_in(dir.path(), &["add", "-A", "--", "."]);
    git_in(dir.path(), &["commit", "-q", "-m", "two"]);
    let new_head = head_oid(dir.path());
    let service = GitCheckpoints::new("git");
    service.untracked_blobs.snapshots().insert(
        root.clone(),
        Snapshot {
            top_level: root.clone(),
            head: old_head,
            config: "0\0".to_string(),
            blobs: vec![UntrackedBlob {
                path: "later.txt".to_string(),
                mode: "100644".to_string(),
                oid: "abc".to_string(),
                size: 6,
                stat: "s".to_string(),
                attributes: "a".to_string(),
            }],
            pending: Vec::new(),
        },
    );
    let result = block_on(service.untracked_blobs.reuse(
        &service,
        ReuseInput {
            cwd: &root,
            top_level: &root,
            head: &new_head,
            env: &[],
        },
    ));
    assert_eq!(result, NOTHING);
}

#[test]
fn reuse_drops_blobs_inside_a_nested_repository() {
    let dir = repo();
    let root = dir.path().to_string_lossy().into_owned();
    std::fs::create_dir_all(dir.path().join("sub").join(".git")).expect("nested");
    std::fs::write(dir.path().join("sub").join("file.txt"), "nested\n").expect("file");
    let stats = expect(block_on(lstat_all(&root, vec!["sub/file.txt".to_string()])));
    let stat = stats[0].as_ref().expect("stat").stat.clone();
    let service = GitCheckpoints::new("git");
    service.untracked_blobs.snapshots().insert(
        root.clone(),
        Snapshot {
            top_level: root.clone(),
            head: "h".to_string(),
            config: "0\0".to_string(),
            blobs: vec![UntrackedBlob {
                path: "sub/file.txt".to_string(),
                mode: "100644".to_string(),
                oid: "abc".to_string(),
                size: 7,
                stat,
                attributes: "a".to_string(),
            }],
            pending: Vec::new(),
        },
    );
    let result = block_on(service.untracked_blobs.reuse(
        &service,
        ReuseInput {
            cwd: &root,
            top_level: &root,
            head: "h",
            env: &[],
        },
    ));
    assert_eq!(result, NOTHING);
}
