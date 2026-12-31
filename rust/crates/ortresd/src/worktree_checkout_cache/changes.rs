//! How two trees differ, as far as moving a cached checkout from one to the other cares.

use std::collections::BTreeSet;
use std::path::Path;

use unicode_normalization::UnicodeNormalization;

use super::{CACHE_INDEX_CONFIG, WorktreeCheckoutCache, git_output, run_of};
use crate::git_execute::DEFAULT_TIMEOUT;

const MAX_LIST_BYTES: usize = 256 * 1024 * 1024;

/// How a case- and normalization-insensitive volume such as default APFS compares names.
pub(super) fn fold_case(file: &str) -> String {
    file.nfc().collect::<String>().to_lowercase()
}

/// Every folder that holds one of `paths`, including the root as "".
pub(super) fn parent_directories<'a>(paths: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    let mut directories = BTreeSet::from([String::new()]);
    for mut path in paths {
        while let Some(slash) = path.rfind('/').filter(|&slash| slash > 0) {
            path = &path[..slash];
            if !directories.insert(path.to_owned()) {
                break;
            }
        }
    }
    directories
}

/// `check-attr --all -z` output: any `filter` attribute counts, as `unset` can also name a driver.
fn names_filter(output: &str) -> bool {
    output
        .split('\0')
        .skip(1)
        .step_by(3)
        .any(|name| name == "filter")
}

pub(super) struct Changes {
    pub count: usize,
    pub attributes: bool,
    pub added: Vec<String>,
    pub deleted: Vec<String>,
    /// Added or changed: what `read-tree -m -u` writes itself.
    pub written: Vec<String>,
}

fn read_changes(output: &str) -> Changes {
    let mut changes = Changes {
        count: 0,
        attributes: false,
        added: Vec::new(),
        deleted: Vec::new(),
        written: Vec::new(),
    };
    let mut fields = output.split('\0');
    while let (Some(status), Some(file)) = (fields.next(), fields.next()) {
        changes.count += 1;
        // `read-tree -m -u` leaves unchanged files alone, even when their attributes changed.
        if file == ".gitattributes" || file.ends_with("/.gitattributes") {
            changes.attributes = true;
        }
        if status == "A" {
            changes.added.push(file.to_owned());
        }
        if status == "D" {
            changes.deleted.push(file.to_owned());
        } else {
            changes.written.push(file.to_owned());
        }
    }
    changes
}

impl WorktreeCheckoutCache {
    pub(super) async fn changed_paths(
        &self,
        git: &str,
        cwd: &str,
        from: &str,
        to: &str,
    ) -> Option<Changes> {
        let args = [
            "diff-tree",
            "-r",
            "-z",
            "--name-status",
            "--no-renames",
            from,
            to,
        ];
        let stdout = git_output(git, "changes", cwd, &args, &[]).await?;
        Some(read_changes(&stdout))
    }

    /// A smudge filter's output can depend on the environment and the network, as with Git LFS.
    pub(super) async fn uses_filter(
        &self,
        git: &str,
        cwd: &str,
        bucket: &Path,
        tree: &str,
    ) -> bool {
        // An index of the tree lets `check-attr` read its `.gitattributes` on any Git version.
        let index = bucket.join(format!(".attributes-{}", uuid::Uuid::new_v4()));
        let env = [("GIT_INDEX_FILE", index.to_string_lossy().into_owned())];
        let run = async |args: &[&str], stdin: Option<String>| {
            let mut run = run_of("filters", cwd, args, &env);
            run.timeout = Some(DEFAULT_TIMEOUT);
            run.max_output = MAX_LIST_BYTES;
            run.stdin = stdin;
            super::succeeded(git, &run).await
        };
        let filtered = async {
            let read_tree = [&CACHE_INDEX_CONFIG[..], &["read-tree", tree]].concat();
            run(&read_tree, None).await?;
            let files = run(&["ls-files", "-z"], None).await?;
            let check = ["check-attr", "--cached", "--all", "-z", "--stdin"];
            let output = run(&check, Some(files)).await?;
            Some(names_filter(&output))
        }
        .await;
        let _ = std::fs::remove_file(&index);
        filtered.unwrap_or(true)
    }

    /// Attributes come from the cloned `.gitattributes` files, which the move leaves unchanged.
    pub(super) async fn writes_with_filter(&self, git: &str, cwd: &str, files: &[String]) -> bool {
        if files.is_empty() {
            return false;
        }
        let mut run = run_of(
            "filters",
            cwd,
            &["check-attr", "--all", "-z", "--stdin"],
            &[],
        );
        run.timeout = Some(DEFAULT_TIMEOUT);
        run.max_output = MAX_LIST_BYTES;
        run.stdin = Some(files.iter().map(|file| format!("{file}\0")).collect());
        let output = super::succeeded(git, &run).await;
        output.is_none_or(|output| names_filter(&output))
    }
}
