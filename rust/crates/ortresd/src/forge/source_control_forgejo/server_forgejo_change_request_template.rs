#![allow(dead_code)]
//! Port of `packages/source-control-forgejo/src/server/forgejoChangeRequestTemplate.ts`.

use std::collections::HashMap;

use ortres_shared::js_text::js_trim;

// Forgejo's Markdown lookup order also preserves Gitea's root, .gitea, .github order.
pub const TEMPLATE_PATHS: [&str; 10] = [
    "PULL_REQUEST_TEMPLATE.md",
    "pull_request_template.md",
    ".forgejo/PULL_REQUEST_TEMPLATE.md",
    ".forgejo/pull_request_template.md",
    ".gitea/PULL_REQUEST_TEMPLATE.md",
    ".gitea/pull_request_template.md",
    ".github/PULL_REQUEST_TEMPLATE.md",
    ".github/pull_request_template.md",
    "docs/PULL_REQUEST_TEMPLATE.md",
    "docs/pull_request_template.md",
];
pub const TEMPLATE_MAX_BYTES: usize = 8_000;
pub const TREE_LIST_MAX_BYTES: usize = 100_000;
pub const TRUNCATION_MARKER: &str = "[truncated]";

fn parse_entry(record: &str) -> Option<(String, String)> {
    let mut rest = record;
    rest = rest.strip_prefix("100")?;
    rest = rest
        .strip_prefix("644")
        .or_else(|| rest.strip_prefix("755"))?;
    rest = rest.strip_prefix(" blob ")?;
    let tab = rest.find('\t')?;
    let object_id = &rest[..tab];
    let path = &rest[tab + 1..];
    if !(40..=64).contains(&object_id.len())
        || !object_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || path.is_empty()
        || path.contains('\n')
    {
        return None;
    }
    Some((path.to_owned(), object_id.to_owned()))
}

/// `execute_git` takes the operation, cwd, arguments, output limit and whether to append the
/// truncation marker. It answers with stdout and whether that was cut short.
pub async fn detect<F, R>(cwd: &str, treeish: &str, execute_git: F) -> Option<String>
where
    F: Fn(&'static str, String, Vec<String>, usize, bool) -> R,
    R: Future<Output = Result<(String, bool), String>>,
{
    let mut list_args: Vec<String> = vec![
        "ls-tree".to_owned(),
        "-z".to_owned(),
        "--full-tree".to_owned(),
        treeish.to_owned(),
        "--".to_owned(),
    ];
    list_args.extend(TEMPLATE_PATHS.iter().map(|path| (*path).to_owned()));
    let (listing, listing_truncated) = execute_git(
        "forgejoChangeRequestTemplate.listTemplates",
        cwd.to_owned(),
        list_args,
        TREE_LIST_MAX_BYTES,
        true,
    )
    .await
    .ok()?;
    if listing_truncated {
        return None;
    }
    let mut objects_by_path: HashMap<String, String> = HashMap::new();
    for record in listing.split('\0') {
        if let Some((path, object_id)) = parse_entry(record) {
            objects_by_path.insert(path, object_id);
        }
    }
    for path in TEMPLATE_PATHS {
        let Some(object_id) = objects_by_path.get(path) else {
            continue;
        };
        let blob_args = vec!["cat-file".to_owned(), "blob".to_owned(), object_id.clone()];
        let (stdout, stdout_truncated) = execute_git(
            "forgejoChangeRequestTemplate.readTemplate",
            cwd.to_owned(),
            blob_args,
            TEMPLATE_MAX_BYTES,
            true,
        )
        .await
        .ok()?;
        let template = js_trim(&stdout);
        if !template.is_empty() {
            return Some(
                if stdout_truncated && !template.ends_with(TRUNCATION_MARKER) {
                    format!("{template}\n\n{TRUNCATION_MARKER}")
                } else {
                    template.to_owned()
                },
            );
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static NEXT_REPO: AtomicU64 = AtomicU64::new(0);

    struct TestRepo {
        cwd: String,
        _path: PathBuf,
    }

    impl TestRepo {
        fn new() -> Self {
            let id = NEXT_REPO.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "ortres-forgejo-pr-template-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("temp repo");
            let cwd = path.to_string_lossy().into_owned();
            let repo = Self { cwd, _path: path };
            repo.run_git(&["init", "--initial-branch=main", "--template="]);
            repo.run_git(&["config", "user.email", "test@example.com"]);
            repo.run_git(&["config", "user.name", "Test User"]);
            repo
        }

        fn run_git(&self, args: &[&str]) -> String {
            let output = Command::new("git")
                .args(args)
                .current_dir(&self.cwd)
                .output()
                .expect("git available");
            assert!(
                output.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).into_owned()
        }

        fn write_template(&self, relative_path: &str, body: &str) {
            let file = Path::new(&self.cwd).join(relative_path);
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent).expect("parent dir");
            }
            std::fs::write(file, body).expect("write template");
        }

        fn commit(&self, message: &str) {
            self.run_git(&["add", "-A"]);
            self.run_git(&["commit", "--allow-empty", "-m", message]);
        }

        fn execute(
            &self,
            args: &[String],
            max_bytes: usize,
            append_marker: bool,
        ) -> (String, bool) {
            let output = Command::new("git")
                .args(args)
                .current_dir(&self.cwd)
                .output()
                .expect("git available");
            assert!(output.status.success(), "git failed");
            let truncated = output.stdout.len() > max_bytes;
            let slice = &output.stdout[..output.stdout.len().min(max_bytes)];
            let mut text = String::from_utf8_lossy(slice).into_owned();
            if truncated && append_marker {
                text.push_str("\n\n[truncated]");
            }
            (text, truncated)
        }

        fn read(&self, treeish: &str) -> Option<String> {
            futures::executor::block_on(detect(
                &self.cwd,
                treeish,
                |_operation, _cwd, args, max_bytes, append| {
                    std::future::ready(Ok(self.execute(&args, max_bytes, append)))
                },
            ))
        }
    }

    impl Drop for TestRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self._path);
        }
    }

    #[test]
    fn reads_the_gitea_template_committed_to_the_target_branch() {
        let repo = TestRepo::new();
        repo.commit("Initial commit");
        repo.run_git(&["branch", "feature"]);
        repo.write_template(".gitea/pull_request_template.md", "## Expected on the PR");
        repo.commit("Set pull request template");
        repo.run_git(&["checkout", "feature"]);
        repo.write_template(".gitea/pull_request_template.md", "## Working tree only");
        assert_eq!(repo.read("main"), Some("## Expected on the PR".to_owned()));
        assert_eq!(repo.read("HEAD"), None);
    }

    #[test]
    fn uses_the_first_non_empty_markdown_template_in_forgejos_lookup_order() {
        let repo = TestRepo::new();
        repo.write_template("pull_request_template.md", " \n");
        repo.write_template(".forgejo/PULL_REQUEST_TEMPLATE.md", "## Forgejo");
        repo.write_template(".gitea/pull_request_template.md", "## Gitea");
        repo.commit("Set pull request template");
        assert_eq!(repo.read("HEAD"), Some("## Forgejo".to_owned()));
        repo.write_template("pull_request_template.md", "## Root");
        repo.commit("Set root template");
        assert_eq!(repo.read("HEAD"), Some("## Root".to_owned()));
    }

    #[test]
    fn rejects_a_committed_template_symlink_and_caps_the_fallback_blob() {
        let repo = TestRepo::new();
        let fallback = "x".repeat(9_000);
        repo.write_template(".github/pull_request_template.md", &fallback);
        repo.write_template("link-target", "README.md");
        repo.commit("Set fallback template");
        let link_blob = repo
            .run_git(&["rev-parse", "HEAD:link-target"])
            .trim()
            .to_owned();
        repo.run_git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{link_blob},pull_request_template.md"),
        ]);
        repo.run_git(&["commit", "-m", "Record a template symlink"]);
        assert_eq!(
            repo.read("HEAD"),
            Some(format!("{}\n\n[truncated]", &fallback[..8_000]))
        );
    }
}
