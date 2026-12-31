//! `worktreeCheckoutCache.test.ts`, and the request the app makes a worktree with.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::*;
use crate::git_worktree_run::{CreateWorktreeInput, CreateWorktreeOptions, create_worktree};
use crate::owned_tables::testing::{TASK_FOLDERS, tables};
use crate::vcs_branch::VcsState;

fn sh(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?}: {stderr}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn write(path: &Path, contents: &str) {
    std::fs::write(path, contents).unwrap();
}

fn executable(path: &Path, contents: &str) {
    use std::os::unix::fs::PermissionsExt;

    write(path, contents);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn commit_all(repo: &Path, message: &str) {
    sh(repo, &["add", "-A"]);
    sh(repo, &["commit", "-qm", message]);
}

fn repository(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    sh(&repo, &["init", "-q", "-b", "main"]);
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@test.com"),
        ("commit.gpgsign", "false"),
        ("filter.probe.smudge", "cat"),
        ("filter.probe.clean", "cat"),
    ] {
        sh(&repo, &["config", key, value]);
    }
    write(
        &repo.join(".gitattributes"),
        "*.bat text eol=crlf\n*.gen filter=probe\n",
    );
    write(&repo.join("README.md"), "# test\n");
    write(&repo.join("run.bat"), "echo hi\r\n");
    std::fs::create_dir(repo.join("src")).unwrap();
    executable(&repo.join("src/tool.sh"), "#!/bin/sh\n");
    std::os::unix::fs::symlink("README.md", repo.join("readme-link")).unwrap();
    commit_all(&repo, "initial");
    repo
}

fn modified_at(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

fn cached_entries(cache_dir: &Path) -> Vec<CacheEntry> {
    files::names(cache_dir)
        .unwrap_or_default()
        .iter()
        .flat_map(|bucket| list_entries(&cache_dir.join(bucket)))
        .collect()
}

/// Whether `worktree` was cloned: a clone keeps the mtime Git gave the cached file, and a
/// checkout writes a new one. `src/tool.sh` is the same in every commit here.
fn cloned(cache_dir: &Path, worktree: &Path) -> bool {
    let written = modified_at(&worktree.join("src/tool.sh"));
    cached_entries(cache_dir)
        .iter()
        .any(|entry| modified_at(&entry.directory.join("files/src/tool.sh")) == written)
}

/// Every tracked file with its mode and contents, so two checkouts can be compared.
fn snapshot(worktree: &Path) -> Vec<(String, u32, Vec<u8>)> {
    use std::os::unix::fs::PermissionsExt;

    sh(worktree, &["ls-files", "-z"])
        .split('\0')
        .filter(|name| !name.is_empty())
        .map(|name| {
            let file = worktree.join(name);
            let stat = std::fs::symlink_metadata(&file).unwrap();
            let contents = if stat.is_symlink() {
                let target = std::fs::read_link(&file).unwrap();
                target.into_os_string().into_encoded_bytes()
            } else {
                std::fs::read(&file).unwrap()
            };
            (name.to_owned(), stat.permissions().mode(), contents)
        })
        .collect()
}

/// Git's recorded stat data matches each file, so status will not re-read them.
fn index_matches_files(worktree: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    let debug = sh(worktree, &["ls-files", "--debug"]);
    let field = |line: &str, name: &str| {
        let (_, rest) = line.split_once(name)?;
        rest.split_whitespace().next()?.parse::<u64>().ok()
    };
    let mut stat = None;
    let mut checked = 0;
    for line in debug.lines() {
        if !line.starts_with(' ') {
            stat = Some(std::fs::symlink_metadata(worktree.join(line)).unwrap());
            continue;
        }
        let stat = stat.as_ref().unwrap();
        if let Some(ino) = field(line, "ino: ")
            && ino != stat.ino() & 0xffff_ffff
        {
            return false;
        }
        if let Some(size) = field(line, "size: ") {
            checked += 1;
            if size != stat.size() {
                return false;
            }
        }
    }
    checked > 0
}

struct Fixture {
    folder: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    cache: Arc<WorktreeCheckoutCache>,
}

impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let repo = repository(&root);
        // Git runs in it, so it has to be there.
        let home = root.join("home");
        std::fs::create_dir(&home).unwrap();
        let home = home.to_string_lossy().into_owned();
        let cache_dir = root.join("caches/worktree-checkouts");
        let cache = WorktreeCheckoutCache::new(cache_dir, home).unwrap();
        Self {
            folder,
            root,
            repo,
            cache,
        }
    }

    fn cache_dir(&self) -> PathBuf {
        self.folder
            .path()
            .canonicalize()
            .unwrap()
            .join("caches/worktree-checkouts")
    }

    /// A new branch `name` of `main` in a worktree of the same name.
    async fn create(&self, name: &str, fast: bool) -> PathBuf {
        let path = self.root.join(name);
        let text = |path: &Path| path.to_str().unwrap().to_owned();
        let (cwd, target) = (text(&self.repo), text(&path));
        let input = CreateWorktreeInput {
            cwd: &cwd,
            ref_name: "main",
            new_ref_name: Some(name),
            base_ref_name: None,
            path: Some(&target),
        };
        let options = CreateWorktreeOptions {
            worktrees_directory: "",
            default_worktrees_dir: "",
            home: "",
            submodules: None,
            checkout_cache: fast.then_some(&self.cache),
            on_checked_out: None,
            progress: None,
            attempt: None,
        };
        create_worktree("git", input, options).await.unwrap();
        self.cache.idle().await;
        path
    }

    async fn build(&self, worktree: &Path) {
        let generation = self.cache.current_generation();
        let path = worktree.to_str().unwrap();
        self.cache.build("git", path, generation).await.unwrap();
    }

    /// A stock worktree of `main`, cached.
    async fn cache_main(&self, name: &str) -> PathBuf {
        let worktree = self.create(name, false).await;
        self.build(&worktree).await;
        worktree
    }

    fn cloned(&self, worktree: &Path) -> bool {
        cloned(&self.cache_dir(), worktree)
    }

    fn only_entry(&self) -> PathBuf {
        let entries = cached_entries(&self.cache_dir());
        assert_eq!(entries.len(), 1);
        entries[0].directory.clone()
    }
}

#[tokio::test]
async fn clones_a_cached_checkout_that_matches_what_git_worktree_add_writes() {
    let fixture = Fixture::new();
    let stock = fixture.cache_main("stock").await;
    let fast = fixture.create("fast", true).await;
    assert!(fixture.cloned(&fast));
    assert_eq!(snapshot(&fast), snapshot(&stock));
    assert_eq!(sh(&fast, &["status", "--porcelain"]), "");
    assert_eq!(sh(&fast, &["rev-parse", "--abbrev-ref", "HEAD"]), "fast");
    assert!(index_matches_files(&fast));
    // The clone has its own files: editing one leaves the cache and the other worktree alone.
    write(&fast.join("README.md"), "changed\n");
    assert_eq!(sh(&stock, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn writes_the_folder_as_the_node_server_did() {
    let fixture = Fixture::new();
    fixture.cache_main("stock").await;
    let entry = fixture.only_entry();
    // `<sha256 of the common folder>/<tree>-<sha256 of settings and attributes>`.
    let common = fixture.repo.join(".git");
    let key = hex::encode(Sha256::digest(common.to_str().unwrap()));
    let bucket = entry.parent().unwrap();
    assert_eq!(bucket.file_name().unwrap().to_str().unwrap(), &key[..16]);
    let name = entry.file_name().unwrap().to_str().unwrap();
    let (tree, fingerprint) = entry_name(name).unwrap();
    assert_eq!(tree, sh(&fixture.repo, &["rev-parse", "main^{tree}"]));
    assert_eq!(fingerprint.len(), 16);
    // Folders backdated to second 1000000, listed as `<mtime in ns>\0<folder>\0`.
    let directories = std::fs::read_to_string(entry.join("directories")).unwrap();
    let mut listed: Vec<&str> = directories.split('\0').collect();
    assert_eq!(listed.pop(), Some(""));
    listed.sort_unstable();
    assert_eq!(listed, ["", "1000000000000000", "1000000000000000", "src"]);
}

#[tokio::test]
async fn moves_an_older_cached_checkout_to_the_requested_commit() {
    let fixture = Fixture::new();
    fixture.cache_main("base").await;
    write(&fixture.repo.join("README.md"), "# newer\n");
    write(&fixture.repo.join("added.txt"), "new file\n");
    std::fs::remove_file(fixture.repo.join("run.bat")).unwrap();
    commit_all(&fixture.repo, "newer");

    let fast = fixture.create("fast", true).await;
    assert!(fixture.cloned(&fast));
    let stock = fixture.create("stock", false).await;
    assert_eq!(snapshot(&fast), snapshot(&stock));
    assert_eq!(sh(&fast, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn checks_out_with_git_when_moving_the_cached_checkout_would_rewrite_too_much() {
    let fixture = Fixture::new();
    let many = fixture.repo.join("many");
    std::fs::create_dir(&many).unwrap();
    for number in 0..4000 {
        write(&many.join(format!("{number}")), "old");
    }
    commit_all(&fixture.repo, "many files");
    fixture.cache_main("cached").await;
    let rewrite = |count: usize, contents: &str| {
        for number in 0..count {
            write(&many.join(format!("{number}")), contents);
        }
        commit_all(&fixture.repo, contents);
    };

    rewrite(1100, "a quarter");
    let quarter = fixture.create("quarter", true).await;
    assert!(fixture.cloned(&quarter));

    // The quarter move cached its own checkout, so this is measured against that one.
    rewrite(3000, "most");
    let most = fixture.create("most", true).await;
    assert!(!fixture.cloned(&most));
    assert_eq!(sh(&most, &["status", "--porcelain"]), "");
    assert_eq!(std::fs::read(most.join("many/2999")).unwrap(), b"most");
}

#[tokio::test]
async fn caches_a_far_newer_commit_by_moving_the_older_cached_checkout() {
    let fixture = Fixture::new();
    fixture.cache_main("base").await;
    std::fs::create_dir(fixture.repo.join("many")).unwrap();
    for index in 0..600 {
        let name = format!("many/{index}.txt");
        write(&fixture.repo.join(name), &format!("{index}\n"));
    }
    write(&fixture.repo.join("README.md"), "# newer\n");
    commit_all(&fixture.repo, "many files");
    let stock = fixture.cache_main("stock").await;
    assert_eq!(cached_entries(&fixture.cache_dir()).len(), 2);

    let fast = fixture.create("fast", true).await;
    assert!(fixture.cloned(&fast));
    assert_eq!(snapshot(&fast), snapshot(&stock));
    assert_eq!(sh(&fast, &["status", "--porcelain"]), "");
    assert!(index_matches_files(&fast));
}

#[tokio::test]
async fn runs_the_post_checkout_hook_as_git_worktree_add_would() {
    let fixture = Fixture::new();
    fixture.cache_main("base").await;
    let marker = fixture.root.join("hook-args");
    let script = format!("#!/bin/sh\necho \"$@\" > \"{}\"\n", marker.display());
    executable(&fixture.repo.join(".git/hooks/post-checkout"), &script);

    let fast = fixture.create("fast", true).await;
    assert!(fixture.cloned(&fast));
    let commit = sh(&fixture.repo, &["rev-parse", "main"]);
    let ran = std::fs::read_to_string(marker).unwrap();
    assert_eq!(ran.trim(), format!("{} {commit} 1", "0".repeat(40)));
}

#[tokio::test]
async fn checks_out_with_git_when_the_checkout_adds_a_post_index_change_hook() {
    let fixture = Fixture::new();
    let marker = fixture.root.join("index-hook-runs");
    std::fs::create_dir(fixture.repo.join(".hooks")).unwrap();
    let script = format!("#!/bin/sh\necho ran >> \"{}\"\n", marker.display());
    write(&fixture.repo.join(".hooks/post-index-change"), &script);
    sh(
        &fixture.repo,
        &["add", "--chmod=+x", ".hooks/post-index-change"],
    );
    sh(&fixture.repo, &["commit", "-qm", "tracked hooks"]);
    fixture.cache_main("base").await;
    sh(&fixture.repo, &["config", "core.hooksPath", ".hooks"]);
    let _ = std::fs::remove_file(&marker);

    let fallback = fixture.create("fallback", true).await;
    assert!(!fixture.cloned(&fallback));
    assert!(marker.exists());
}

#[tokio::test]
async fn clones_the_branch_git_checks_out_when_a_tag_has_the_same_name() {
    let fixture = Fixture::new();
    sh(&fixture.repo, &["tag", "fast"]);
    write(&fixture.repo.join("README.md"), "# newer\n");
    commit_all(&fixture.repo, "newer");
    let stock = fixture.cache_main("stock").await;

    let fast = fixture.create("fast", true).await;
    assert!(fixture.cloned(&fast));
    assert_eq!(snapshot(&fast), snapshot(&stock));
    assert_eq!(sh(&fast, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn does_not_cache_checkouts_whose_attributes_name_a_filter() {
    let fixture = Fixture::new();
    write(&fixture.repo.join(".gitattributes"), "*.bin filter=lfs\n");
    write(&fixture.repo.join("asset.bin"), "pointer\n");
    commit_all(&fixture.repo, "lfs");
    fixture.cache_main("stock").await;
    let next = fixture.create("next", true).await;
    assert_eq!(cached_entries(&fixture.cache_dir()).len(), 0);
    assert!(!fixture.cloned(&next));
}

async fn checks_out_with_git_when(change: impl FnOnce(&Fixture)) {
    let fixture = Fixture::new();
    fixture.cache_main("base").await;
    change(&fixture);

    let created = fixture.create("fallback", true).await;
    assert!(!fixture.cloned(&created));
    let stock = fixture.create("stock", false).await;
    assert_eq!(snapshot(&created), snapshot(&stock));
    assert_eq!(sh(&created, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn checks_out_with_git_when_a_cached_file_changed() {
    checks_out_with_git_when(|fixture| {
        let file = fixture.only_entry().join("files/README.md");
        write(&file, "tampered with\n");
    })
    .await;
}

#[tokio::test]
async fn checks_out_with_git_when_a_file_was_added_to_the_cache() {
    checks_out_with_git_when(|fixture| {
        let file = fixture.only_entry().join("files/src/extra.txt");
        write(&file, "extra\n");
    })
    .await;
}

#[tokio::test]
async fn checks_out_with_git_when_the_checkout_settings_changed() {
    checks_out_with_git_when(|fixture| {
        sh(&fixture.repo, &["config", "core.autocrlf", "true"]);
    })
    .await;
}

/// Moving the cached checkout forward would keep README.md's old line endings.
#[tokio::test]
async fn checks_out_with_git_when_attributes_changed_since_the_cached_commit() {
    checks_out_with_git_when(|fixture| {
        let attributes = "*.bat text eol=crlf\n*.gen filter=probe\n*.md text eol=crlf\n";
        write(&fixture.repo.join(".gitattributes"), attributes);
        sh(&fixture.repo, &["commit", "-qam", "crlf markdown"]);
    })
    .await;
}

/// On a case-insensitive volume the new file would land in the cached `src` folder.
#[tokio::test]
async fn checks_out_with_git_when_a_new_folders_name_differs_only_in_case() {
    checks_out_with_git_when(|fixture| {
        // Plumbing, because a case-insensitive volume cannot hold both folders.
        let file = fixture.root.join("b.txt");
        write(&file, "b\n");
        let blob = sh(
            &fixture.repo,
            &["hash-object", "-w", file.to_str().unwrap()],
        );
        let entry = format!("100644,{blob},Src/b.txt");
        sh(
            &fixture.repo,
            &["update-index", "--add", "--cacheinfo", &entry],
        );
        sh(&fixture.repo, &["commit", "-qm", "case folder"]);
    })
    .await;
}

/// Git would run this hook during its own checkout, with its own environment.
#[tokio::test]
async fn checks_out_with_git_when_the_move_adds_a_post_index_change_hook() {
    checks_out_with_git_when(|fixture| {
        std::fs::create_dir(fixture.repo.join(".hooks")).unwrap();
        write(
            &fixture.repo.join(".hooks/post-index-change"),
            "#!/bin/sh\n",
        );
        sh(
            &fixture.repo,
            &["add", "--chmod=+x", ".hooks/post-index-change"],
        );
        sh(&fixture.repo, &["commit", "-qm", "hook"]);
        sh(&fixture.repo, &["config", "core.hooksPath", ".hooks"]);
    })
    .await;
}

/// The cached tree has the rule but no matching file; the move would run the filter itself.
#[tokio::test]
async fn checks_out_with_git_when_the_move_adds_a_file_that_uses_a_filter() {
    checks_out_with_git_when(|fixture| {
        write(&fixture.repo.join("asset.gen"), "generated\n");
        commit_all(&fixture.repo, "generated asset");
    })
    .await;
}

#[tokio::test]
async fn clearing_deletes_the_cache_and_drops_the_builds_from_before() {
    let fixture = Fixture::new();
    let stock = fixture.cache_main("stock").await;
    let before = fixture.cache.current_generation();
    fixture.cache.clear().unwrap().await.unwrap();
    assert!(!fixture.cache_dir().exists());
    let built = fixture
        .cache
        .build("git", stock.to_str().unwrap(), before)
        .await;
    assert_eq!(built, Err("the cache was cleared".to_owned()));
    assert_eq!(cached_entries(&fixture.cache_dir()).len(), 0);
}

fn aged(path: &Path, age: Duration) {
    let folder = std::fs::File::open(path).unwrap();
    folder.set_modified(SystemTime::now() - age).unwrap();
}

#[tokio::test]
async fn keeps_three_checkouts_of_a_repository_and_a_month_of_unused_ones() {
    let fixture = Fixture::new();
    let cache_dir = fixture.cache_dir();
    let others = cache_dir.join("other");
    let recent = cache_dir.join("recent");
    let day = Duration::from_secs(24 * 60 * 60);
    for (folder, age) in [(&others, day * 31), (&recent, day * 29)] {
        std::fs::create_dir_all(folder).unwrap();
        aged(folder, age);
    }
    fixture.cache_main("base").await;
    let bucket = fixture.only_entry().parent().unwrap().to_path_buf();
    assert!(!others.exists());
    assert!(recent.exists());
    // Three older entries, of trees no commit has.
    for (tree, age) in [("a", 1), ("b", 2), ("c", 3)] {
        let name = format!("{}-{}", tree.repeat(40), "0".repeat(16));
        std::fs::create_dir(bucket.join(&name)).unwrap();
        aged(&bucket.join(&name), day * age);
    }
    write(&fixture.repo.join(".gitattributes"), "*.md text eol=lf\n");
    commit_all(&fixture.repo, "attributes");
    fixture.cache_main("next").await;
    let mut kept: Vec<String> = list_entries(&bucket)
        .into_iter()
        .map(|entry| entry.tree)
        .collect();
    assert_eq!(kept.len(), 3);
    assert!(kept.contains(&"a".repeat(40)));
    kept.retain(|tree| *tree == "b".repeat(40) || *tree == "c".repeat(40));
    assert_eq!(kept, Vec::<String>::new());
}

/// `vcs.createWorktree` as the app sends it, the setting read as a running server reads it.
#[tokio::test]
async fn a_requested_worktree_comes_from_the_cache_only_with_the_setting_on() {
    let fixture = Fixture::new();
    let repo = fixture.repo.to_str().unwrap().to_owned();
    let base_dir = fixture.root.join("base");
    let cache_dir = base_dir.join("caches/worktree-checkouts");
    let home = fixture.root.join("home").to_string_lossy().into_owned();
    let cache = WorktreeCheckoutCache::new(cache_dir.clone(), home.clone()).unwrap();

    let tables = tables().with_projects(&[("shop", &repo)]);
    tables.node().execute_batch(TASK_FOLDERS).unwrap();
    let vcs = Arc::new(VcsState::default());
    vcs.set_git(Some("git".to_owned()));
    vcs.set_collation_ported(true);
    vcs.set_checkout_cache(Arc::clone(&cache));
    let fast = Arc::new(AtomicBool::new(false));
    let setting = Arc::clone(&fast);
    let answers = crate::git_without_node::answer_here(crate::git_without_node::Inputs {
        vcs: Arc::clone(&vcs),
        tables: Arc::clone(&tables.owned),
        settings: Arc::new(move || {
            let on = setting.load(Ordering::SeqCst);
            let settings = json!({ "fastWorktreeCheckout": on, "worktreesDirectory": "" });
            Box::pin(std::future::ready(Some(Arc::new(settings))))
        }),
        should_run_scope_work: Arc::new(|_| Box::pin(std::future::ready(false))),
        hosts: Arc::new(|| None),
        base_dir: base_dir.to_string_lossy().into_owned(),
        home,
    });
    vcs.node().answer_here(answers);

    let create = async |branch: &str| {
        let payload = json!({ "cwd": repo, "refName": "main", "newRefName": branch, "path": null });
        let created =
            crate::vcs_write::create_worktree(&vcs, "git", &payload, &tables.owned, &[]).await;
        let created: Value = created.unwrap();
        cache.idle().await;
        PathBuf::from(created["worktree"]["path"].as_str().unwrap())
    };

    create("off").await;
    assert!(!cache_dir.exists());

    fast.store(true, Ordering::SeqCst);
    let first = create("first").await;
    assert_eq!(cached_entries(&cache_dir).len(), 1);
    assert!(!cloned(&cache_dir, &first));

    let second = create("second").await;
    assert!(cloned(&cache_dir, &second));
    assert!(index_matches_files(&second));
    assert_eq!(sh(&second, &["status", "--porcelain"]), "");
    assert_eq!(snapshot(&second), snapshot(&first));
}
