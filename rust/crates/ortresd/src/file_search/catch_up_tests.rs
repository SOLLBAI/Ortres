//! A picker that does not watch keeps fff blind to later writes, as it is to those made
//! before its watch starts.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::super::contents::{self, ContentIndexes};
use super::super::*;
use super::{MAX_OVERFLOW_FILES, apply};
use std::collections::BTreeSet;
use std::path::PathBuf;

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The indexes of `cwd` as production makes them, with `change` made after fff's walk.
async fn indexes_after(cwd: &str, change: impl Fn()) -> (Arc<Indexes>, ContentIndexes) {
    let walked_since = SystemTime::now();
    let mut pickers = Vec::new();
    for content_index in [false, true] {
        let picker = start_picker(cwd, content_index, false).await.unwrap();
        assert!(picker.wait_for_indexing_complete(Duration::from_secs(600)));
        pickers.push(picker);
    }
    change();
    let paths = Arc::new(Indexes::default());
    let contents = ContentIndexes::default();
    for (picker, indexes) in pickers.into_iter().zip([&paths, &contents.indexes]) {
        let index = Index::adopt("git", cwd, picker, walked_since, false)
            .await
            .unwrap();
        let mut caught_up = index.caught_up.clone();
        indexes.slots.lock().unwrap().insert(
            cwd.to_string(),
            Arc::new(Slot {
                index: tokio::sync::OnceCell::new_with(Some(Some(index))),
                last_searched: Mutex::new(Instant::now()),
            }),
        );
        caught_up.wait_for(|done| *done).await.expect("caught up");
    }
    (paths, contents)
}

async fn listed(paths: &Arc<Indexes>, cwd: &str) -> BTreeSet<String> {
    let found = list(paths, "git", "", cwd).await.unwrap().unwrap();
    found
        .entries
        .into_iter()
        .filter(|entry| entry.kind == Kind::File)
        .map(|entry| entry.path)
        .collect()
}

async fn holding(contents: &ContentIndexes, cwd: &str, query: &str) -> BTreeSet<String> {
    let input = contents::ContentInput {
        cwd: cwd.to_string(),
        query: query.to_string(),
        limit: 500,
        case_sensitive: false,
        whole_word: false,
        use_regex: false,
    };
    let found = contents::search(contents, "git", "", &input).await.unwrap();
    found.matches.into_iter().map(|found| found.path).collect()
}

fn set(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(|path| (*path).to_string()).collect()
}

fn key(dir: &tempfile::TempDir) -> String {
    ortres_fs::ignored::workspace_root(dir.path().to_str().unwrap(), "").unwrap()
}

#[tokio::test]
async fn lists_what_changed_in_a_repository_before_the_watch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let output = std::process::Command::new("git")
        .args(["init", "-q"])
        .env_remove("GIT_DIR")
        .current_dir(root)
        .output()
        .expect("git runs");
    assert!(output.status.success());
    write(root, ".gitignore", "built/\n*.log\n");
    write(root, "edited.txt", "before\n");
    write(root, "removed.txt", "needle\n");
    write(root, "old/deep/inside.txt", "needle\n");
    let cwd = key(&dir);

    let (paths, contents) = indexes_after(&cwd, || {
        write(root, "edited.txt", "the needle is in here now\n");
        write(root, "added.txt", "needle\n");
        write(root, "new/deep/added.txt", "needle\n");
        write(root, "built/output.txt", "needle\n");
        write(root, "trace.log", "needle\n");
        std::fs::remove_file(root.join("removed.txt")).unwrap();
        std::fs::remove_dir_all(root.join("old")).unwrap();
    })
    .await;

    assert_eq!(
        listed(&paths, &cwd).await,
        set(&[
            ".gitignore",
            "added.txt",
            "edited.txt",
            "new/deep/added.txt"
        ])
    );
    assert_eq!(
        holding(&contents, &cwd, "needle").await,
        set(&["added.txt", "edited.txt", "new/deep/added.txt"])
    );
}

#[tokio::test]
async fn skips_what_the_walk_skips_outside_a_repository() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "first.txt", "");
    write(root, ".ignore", "private/\n");
    let cwd = key(&dir);

    let (paths, _) = indexes_after(&cwd, || {
        write(root, "src/added.txt", "");
        write(root, ".hidden", "");
        write(root, "private/secret.txt", "");
        write(root, "node_modules/pkg/index.js", "");
        write(root, "web/node_modules/pkg/index.js", "");
    })
    .await;

    assert_eq!(
        listed(&paths, &cwd).await,
        set(&["first.txt", "src/added.txt"])
    );
}

#[tokio::test]
async fn walks_once_more_for_more_files_than_fff_takes_between_walks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "first.txt", "");
    let cwd = key(&dir);
    let added = MAX_OVERFLOW_FILES + 10;

    let (paths, _) = indexes_after(&cwd, || {
        for file in 0..added {
            write(root, &format!("added/{file}.txt"), "");
        }
    })
    .await;

    assert_eq!(listed(&paths, &cwd).await.len(), added + 1);
}

/// A walked picker that does not watch, over a folder with one file.
async fn walked(dir: &tempfile::TempDir) -> SharedFilePicker {
    write(dir.path(), "first.txt", "");
    let picker = start_picker(&key(dir), false, false).await.unwrap();
    assert!(picker.wait_for_indexing_complete(Duration::from_secs(600)));
    picker
}

fn live(picker: &SharedFilePicker) -> usize {
    picker.read().unwrap().as_ref().unwrap().live_file_count()
}

#[tokio::test]
async fn adds_no_more_files_than_fff_has_room_for() {
    let dir = tempfile::tempdir().unwrap();
    let picker = walked(&dir).await;
    let base = PathBuf::from(key(&dir));
    let added: Vec<String> = (0..MAX_OVERFLOW_FILES + 10)
        .map(|file| format!("added/{file}.txt"))
        .collect();
    for file in &added {
        write(&base, file, "");
    }

    let full = apply(&picker, &base, &added, Vec::new(), Vec::new());

    assert_eq!(full, Some(true));
    assert_eq!(live(&picker), 1 + MAX_OVERFLOW_FILES);
}

#[tokio::test]
async fn does_not_list_a_file_deleted_since_it_was_found() {
    let dir = tempfile::tempdir().unwrap();
    let picker = walked(&dir).await;
    let base = PathBuf::from(key(&dir));
    let found = ["gone.txt".to_string(), "first.txt".to_string()];
    std::fs::remove_file(base.join("first.txt")).unwrap();

    let full = apply(&picker, &base, &found, Vec::new(), Vec::new());

    assert_eq!(full, Some(false));
    assert_eq!(live(&picker), 0);
}

/// A `.git` that leads nowhere makes git answer with an error there.
#[tokio::test]
async fn adds_nothing_where_git_cannot_say_what_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let output = std::process::Command::new("git")
        .args(["init", "-q"])
        .env_remove("GIT_DIR")
        .current_dir(root)
        .output()
        .expect("git runs");
    assert!(output.status.success());
    write(root, "broken/.git", "gitdir: nowhere\n");
    write(root, "broken/first.txt", "");
    let cwd = key(&dir);

    let (paths, _) = indexes_after(&cwd, || {
        write(root, "broken/.env", "");
        write(root, "broken/added.txt", "");
        write(root, "added.txt", "");
    })
    .await;

    assert_eq!(
        listed(&paths, &cwd).await,
        set(&["added.txt", "broken/first.txt"])
    );
}
