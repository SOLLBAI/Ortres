//! `gitIndexStat.test.ts`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use pretty_assertions::assert_eq;

use super::*;

fn git(cwd: &Path, args: &[&str], index: Option<&Path>) -> String {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?}: {stderr}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A checkout in `source` that Git wrote with its own index, then copied to `copy` the way a
/// clone would: same contents and mtimes, new inodes and ctimes.
struct Copied {
    folder: tempfile::TempDir,
    repo: PathBuf,
    source: PathBuf,
    source_index: PathBuf,
    copy: PathBuf,
}

fn copied_checkout() -> Copied {
    use std::os::unix::fs::PermissionsExt;

    let folder = tempfile::tempdir().unwrap();
    let root = folder.path();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"], None);
    let clean = "echo read >> ../clean-runs; cat";
    git(&repo, &["config", "filter.probe.clean", clean], None);
    std::fs::write(repo.join(".gitattributes"), "*.txt filter=probe\n").unwrap();
    std::fs::create_dir(repo.join("nested")).unwrap();
    std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
    std::fs::write(repo.join("nested/b.txt"), "beta\n").unwrap();
    std::fs::write(repo.join("run.sh"), "#!/bin/sh\n").unwrap();
    let executable = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(repo.join("run.sh"), executable).unwrap();
    std::os::unix::fs::symlink("a.txt", repo.join("link")).unwrap();
    git(&repo, &["add", "."], None);
    let commit = [
        "-c",
        "user.name=T",
        "-c",
        "user.email=t@t",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "init",
    ];
    git(&repo, &commit, None);
    let tree = git(&repo, &["rev-parse", "HEAD^{tree}"], None);
    let source = root.join("source");
    let source_index = root.join("source.index");
    std::fs::create_dir(&source).unwrap();
    let work_tree = format!("--work-tree={}", source.display());
    let read = [
        "-c",
        "index.version=2",
        &work_tree,
        "read-tree",
        "--reset",
        "-u",
        tree.trim(),
    ];
    git(&repo, &read, Some(&source_index));
    // Old mtimes keep every entry clear of Git's racy-clean re-read.
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for name in ["a.txt", "nested/b.txt", "run.sh", ".gitattributes"] {
        let file = std::fs::File::open(source.join(name)).unwrap();
        file.set_modified(old).unwrap();
    }
    let refresh = [
        "-c",
        "index.version=2",
        &work_tree,
        "update-index",
        "-q",
        "--refresh",
    ];
    git(&repo, &refresh, Some(&source_index));
    let copy = root.join("copy");
    let copied = Command::new("cp").arg("-a").args([&source, &copy]).status();
    assert!(copied.unwrap().success());
    // Setup ran the filter itself; only reads after this point count.
    let _ = std::fs::remove_file(root.join("clean-runs"));
    Copied {
        repo,
        source,
        source_index,
        copy,
        folder,
    }
}

fn parsed(index: &Path) -> Option<ParsedIndex> {
    parse_index(std::fs::read(index).unwrap())
}

fn paths(index: &ParsedIndex) -> Vec<&str> {
    index
        .entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect()
}

fn stat_all(root: &Path, index: &ParsedIndex) -> Vec<Option<IndexEntryStat>> {
    paths(index)
        .into_iter()
        .map(|path| {
            std::fs::symlink_metadata(root.join(path))
                .ok()
                .map(|stat| index_entry_stat(&stat))
        })
        .collect()
}

#[test]
fn makes_git_trust_copied_files_without_reading_them() {
    let fixture = copied_checkout();
    let index = parsed(&fixture.source_index).unwrap();
    assert_eq!(
        paths(&index),
        [".gitattributes", "a.txt", "link", "nested/b.txt", "run.sh"]
    );
    let restated = restat_index(&index, &stat_all(&fixture.copy, &index), true).unwrap();
    let copy_index = fixture.folder.path().join("copy.index");
    std::fs::write(&copy_index, restated).unwrap();
    let work_tree = format!("--work-tree={}", fixture.copy.display());
    let status = [&work_tree, "status", "--porcelain", "--untracked-files=no"];
    assert_eq!(git(&fixture.repo, &status, Some(&copy_index)), "");
    assert!(!fixture.folder.path().join("clean-runs").exists());
}

#[test]
fn rejects_a_copy_whose_file_no_longer_matches_what_git_recorded() {
    let fixture = copied_checkout();
    let index = parsed(&fixture.source_index).unwrap();
    std::fs::write(fixture.copy.join("a.txt"), "ALPHA\n").unwrap();
    let stats = stat_all(&fixture.copy, &index);
    assert!(restat_index(&index, &stats, true).is_none());
    assert!(restat_index(&index, &stats, false).is_some());
}

#[test]
fn rejects_two_tracked_paths_that_are_one_file() {
    let fixture = copied_checkout();
    let index = parsed(&fixture.source_index).unwrap();
    std::fs::remove_file(fixture.copy.join("nested/b.txt")).unwrap();
    std::fs::hard_link(
        fixture.copy.join("a.txt"),
        fixture.copy.join("nested/b.txt"),
    )
    .unwrap();
    assert!(restat_index(&index, &stat_all(&fixture.copy, &index), false).is_none());
}

#[test]
fn leaves_indexes_it_cannot_rewrite_safely_to_git() {
    let fixture = copied_checkout();
    let work_tree = format!("--work-tree={}", fixture.source.display());
    let version = [&work_tree, "update-index", "--index-version", "4"];
    git(&fixture.repo, &version, Some(&fixture.source_index));
    assert!(parsed(&fixture.source_index).is_none());
}
