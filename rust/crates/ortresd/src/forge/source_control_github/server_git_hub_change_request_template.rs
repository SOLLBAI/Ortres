#![allow(dead_code)]
#![allow(clippy::type_complexity)]

use std::future::Future;
use std::pin::Pin;

use ortres_shared::js_text::js_trim;

use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};

pub const TEMPLATE_MAX_BYTES: usize = 8_000;
pub const TREE_LIST_MAX_BYTES: usize = 100_000;
pub const TRUNCATION_MARKER: &str = "[truncated]";

pub const TEMPLATE_PATHS: [&str; 12] = [
    ".github/pull_request_template.md",
    ".github/PULL_REQUEST_TEMPLATE.md",
    ".github/pull_request_template.txt",
    ".github/PULL_REQUEST_TEMPLATE.txt",
    "pull_request_template.md",
    "PULL_REQUEST_TEMPLATE.md",
    "pull_request_template.txt",
    "PULL_REQUEST_TEMPLATE.txt",
    "docs/pull_request_template.md",
    "docs/PULL_REQUEST_TEMPLATE.md",
    "docs/pull_request_template.txt",
    "docs/PULL_REQUEST_TEMPLATE.txt",
];

pub const TEMPLATE_DIRECTORIES: [&str; 6] = [
    ".github/PULL_REQUEST_TEMPLATE",
    ".github/pull_request_template",
    "PULL_REQUEST_TEMPLATE",
    "pull_request_template",
    "docs/PULL_REQUEST_TEMPLATE",
    "docs/pull_request_template",
];

pub type ExecuteGit =
    for<'a, 'b> fn(
        &'a GitRun<'b>,
    ) -> Pin<Box<dyn Future<Output = Result<GitResult, GitFailure>> + Send + 'a>>;

fn execute_git_default<'a, 'b>(
    run: &'a GitRun<'b>,
) -> Pin<Box<dyn Future<Output = Result<GitResult, GitFailure>> + Send + 'a>> {
    Box::pin(execute_git("git", run))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateTreeEntry {
    pub object_id: String,
    pub path: String,
}

pub fn parse_template_tree_entries(output: &str) -> Vec<TemplateTreeEntry> {
    let mut entries = Vec::new();
    for record in output.split('\0') {
        if record.is_empty() {
            continue;
        }
        let Some(separator) = record.find('\t') else {
            continue;
        };
        let mut parts = record[..separator].split(' ');
        let mode = parts.next().unwrap_or("");
        let kind = parts.next().unwrap_or("");
        let object_id = parts.next().unwrap_or("");
        let valid_object_id = (40..=64).contains(&object_id.len())
            && object_id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        if kind != "blob" || (mode != "100644" && mode != "100755") || !valid_object_id {
            continue;
        }
        entries.push(TemplateTreeEntry {
            object_id: object_id.to_string(),
            path: record[separator + 1..].to_string(),
        });
    }
    entries
}

pub async fn read_template_blob(
    cwd: &str,
    execute: ExecuteGit,
    entry: &TemplateTreeEntry,
) -> Result<Option<String>, GitFailure> {
    let mut run = GitRun::new(
        "gitHubChangeRequestTemplate.readTemplateBlob",
        cwd,
        vec![
            "cat-file".to_string(),
            "blob".to_string(),
            entry.object_id.clone(),
        ],
    );
    run.max_output = TEMPLATE_MAX_BYTES;
    run.append_truncation_marker = true;
    let result = execute(&run).await?;
    let template = js_trim(&result.stdout);
    if template.is_empty() {
        return Ok(None);
    }
    if result.stdout_truncated && !template.ends_with(TRUNCATION_MARKER) {
        return Ok(Some(format!("{template}\n\n{TRUNCATION_MARKER}")));
    }
    Ok(Some(template.to_string()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectoryTemplateResult {
    None,
    Ambiguous,
    Template { template: String },
}

pub async fn read_template_directory(
    cwd: &str,
    execute: ExecuteGit,
    entries: &[TemplateTreeEntry],
    directory: &str,
) -> Result<DirectoryTemplateResult, GitFailure> {
    let prefix = format!("{directory}/");
    let candidates: Vec<&TemplateTreeEntry> = entries
        .iter()
        .filter(|entry| {
            if !entry.path.starts_with(&prefix) {
                return false;
            }
            let relative_path = &entry.path[prefix.len()..];
            !relative_path.contains('/')
                && (relative_path.to_ascii_lowercase().ends_with(".md")
                    || relative_path.to_ascii_lowercase().ends_with(".txt"))
        })
        .collect();
    let mut templates: Vec<String> = Vec::new();
    for entry in candidates {
        if let Some(template) = read_template_blob(cwd, execute, entry).await? {
            templates.push(template);
            if templates.len() > 1 {
                return Ok(DirectoryTemplateResult::Ambiguous);
            }
        }
    }
    match templates.into_iter().next() {
        Some(template) => Ok(DirectoryTemplateResult::Template { template }),
        None => Ok(DirectoryTemplateResult::None),
    }
}

fn directory_prefix(path: &str) -> &str {
    match path.rfind('/') {
        Some(index) => &path[..index + 1],
        None => "",
    }
}

async fn detect_inner(
    cwd: &str,
    treeish: &str,
    execute: ExecuteGit,
) -> Result<Option<String>, GitFailure> {
    let mut grep_args = vec![
        "grep".to_string(),
        "-G".to_string(),
        "--no-color".to_string(),
        "-l".to_string(),
        "-z".to_string(),
        "--full-name".to_string(),
        "--no-recurse-submodules".to_string(),
        "-e".to_string(),
        "^".to_string(),
        treeish.to_string(),
        "--".to_string(),
    ];
    for path in TEMPLATE_PATHS {
        grep_args.push(format!(":(top,icase,literal){path}"));
    }
    let mut grep_run = GitRun::new(
        "gitHubChangeRequestTemplate.findTemplatePaths",
        cwd,
        grep_args,
    );
    grep_run.max_output = TREE_LIST_MAX_BYTES;
    let prefix = format!("{treeish}:");
    let paths: Vec<String> = match execute(&grep_run).await {
        Ok(result) => {
            if result.stdout_truncated {
                Vec::new()
            } else {
                result
                    .stdout
                    .split('\0')
                    .filter(|path| path.starts_with(&prefix))
                    .map(|path| path[treeish.len() + 1..].to_string())
                    .collect()
            }
        }
        Err(_) => Vec::new(),
    };

    let mut list_args = vec![
        "ls-tree".to_string(),
        "-r".to_string(),
        "-z".to_string(),
        "--full-tree".to_string(),
        treeish.to_string(),
        "--".to_string(),
    ];
    let mut seen = std::collections::HashSet::new();
    for path in TEMPLATE_PATHS {
        if seen.insert(path.to_string()) {
            list_args.push(path.to_string());
        }
    }
    for path in &paths {
        if seen.insert(path.clone()) {
            list_args.push(path.clone());
        }
    }
    for directory in TEMPLATE_DIRECTORIES {
        list_args.push(directory.to_string());
    }
    let mut list_run = GitRun::new("gitHubChangeRequestTemplate.listTemplates", cwd, list_args);
    list_run.max_output = TREE_LIST_MAX_BYTES;
    list_run.append_truncation_marker = true;
    let result = execute(&list_run).await?;
    if result.stdout_truncated {
        return Ok(None);
    }

    let entries = parse_template_tree_entries(&result.stdout);
    let mut candidates: Vec<TemplateTreeEntry> = Vec::new();
    for location in [".github/", "", "docs/"] {
        let location_paths: Vec<&str> = TEMPLATE_PATHS
            .iter()
            .copied()
            .filter(|path| directory_prefix(path) == location)
            .collect();
        for path in &location_paths {
            for entry in &entries {
                if entry.path == *path {
                    candidates.push(entry.clone());
                }
            }
        }
        for entry in &entries {
            if !location_paths.iter().any(|path| *path == entry.path)
                && location_paths
                    .iter()
                    .any(|path| path.to_lowercase() == entry.path.to_lowercase())
            {
                candidates.push(entry.clone());
            }
        }
    }
    for entry in candidates {
        if let Some(template) = read_template_blob(cwd, execute, &entry).await? {
            return Ok(Some(template));
        }
    }

    for directory in TEMPLATE_DIRECTORIES {
        match read_template_directory(cwd, execute, &entries, directory).await? {
            DirectoryTemplateResult::Template { template } => return Ok(Some(template)),
            DirectoryTemplateResult::Ambiguous => return Ok(None),
            DirectoryTemplateResult::None => {}
        }
    }
    Ok(None)
}

pub async fn detect(cwd: &str, treeish: &str, execute: ExecuteGit) -> Option<String> {
    detect_inner(cwd, treeish, execute)
        .await
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::*;
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use tempfile::TempDir;

    struct Repo {
        _temp: TempDir,
        cwd: String,
    }

    fn run_git(cwd: &str, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn temp_repo() -> Repo {
        let temp = tempfile::tempdir().expect("tempdir");
        let cwd = temp.path().to_string_lossy().into_owned();
        run_git(&cwd, &["init", "--initial-branch=main"]);
        run_git(&cwd, &["config", "user.email", "test@example.com"]);
        run_git(&cwd, &["config", "user.name", "Test User"]);
        run_git(&cwd, &["config", "core.autocrlf", "false"]);
        run_git(&cwd, &["config", "commit.gpgsign", "false"]);
        Repo { _temp: temp, cwd }
    }

    fn write_template(cwd: &str, relative_path: &str, contents: &str) -> String {
        let path = Path::new(cwd).join(relative_path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parents");
        }
        fs::write(&path, contents).expect("write");
        path.to_string_lossy().into_owned()
    }

    fn commit_templates(cwd: &str) {
        run_git(cwd, &["add", "-A"]);
        run_git(
            cwd,
            &[
                "commit",
                "--allow-empty",
                "-m",
                "Add pull request templates",
            ],
        );
    }

    async fn detect_template(cwd: &str, treeish: &str) -> Option<String> {
        detect(cwd, treeish, execute_git_default).await
    }

    #[tokio::test]
    async fn reads_templates_from_the_requested_base_tree() {
        let repo = temp_repo();
        write_template(&repo.cwd, "README.md", "initial\n");
        commit_templates(&repo.cwd);
        run_git(&repo.cwd, &["branch", "feature"]);
        write_template(
            &repo.cwd,
            ".github/pull_request_template.md",
            "base template",
        );
        commit_templates(&repo.cwd);
        run_git(&repo.cwd, &["checkout", "feature"]);

        assert_eq!(detect_template(&repo.cwd, "HEAD").await, None);
        assert_eq!(
            detect_template(&repo.cwd, "main").await.as_deref(),
            Some("base template")
        );
    }

    #[tokio::test]
    async fn uses_the_first_non_empty_template_in_the_configured_path_order() {
        let repo = temp_repo();
        write_template(&repo.cwd, ".github/pull_request_template.md", " \n");
        write_template(
            &repo.cwd,
            ".github/PULL_REQUEST_TEMPLATE.md",
            "  ## Preferred template  \n",
        );
        write_template(&repo.cwd, "pull_request_template.md", "## Later template");
        commit_templates(&repo.cwd);

        assert_eq!(
            detect_template(&repo.cwd, "HEAD").await.as_deref(),
            Some("## Preferred template")
        );
    }

    macro_rules! directory_test {
        ($name:ident, $directory:literal) => {
            #[tokio::test]
            async fn $name() {
                let repo = temp_repo();
                write_template(
                    &repo.cwd,
                    &format!("{}/template.MD", $directory),
                    "directory template",
                );
                commit_templates(&repo.cwd);
                assert_eq!(
                    detect_template(&repo.cwd, "HEAD").await.as_deref(),
                    Some("directory template")
                );
            }
        };
    }

    directory_test!(
        recognizes_dot_github_pull_request_template_directory,
        ".github/PULL_REQUEST_TEMPLATE"
    );
    directory_test!(
        recognizes_dot_github_lower_pull_request_template_directory,
        ".github/pull_request_template"
    );
    directory_test!(
        recognizes_pull_request_template_directory,
        "PULL_REQUEST_TEMPLATE"
    );
    directory_test!(
        recognizes_lower_pull_request_template_directory,
        "pull_request_template"
    );
    directory_test!(
        recognizes_docs_pull_request_template_directory,
        "docs/PULL_REQUEST_TEMPLATE"
    );
    directory_test!(
        recognizes_docs_lower_pull_request_template_directory,
        "docs/pull_request_template"
    );

    #[cfg(unix)]
    #[tokio::test]
    async fn skips_unusable_directory_entries_and_uses_the_one_valid_template() {
        use std::os::unix::fs::symlink;

        let repo = temp_repo();
        let template_directory = Path::new(&repo.cwd).join(".github/PULL_REQUEST_TEMPLATE");
        fs::create_dir_all(template_directory.join("b-directory.md")).expect("directory");
        fs::write(template_directory.join("a-empty.md"), " \n").expect("empty");
        symlink(
            template_directory.join("missing.md"),
            template_directory.join("c-broken.md"),
        )
        .expect("symlink");
        fs::write(template_directory.join("z-valid.md"), "valid").expect("valid");
        commit_templates(&repo.cwd);

        assert_eq!(
            detect_template(&repo.cwd, "HEAD").await.as_deref(),
            Some("valid")
        );
    }

    #[tokio::test]
    async fn does_not_guess_between_multiple_directory_templates() {
        let repo = temp_repo();
        write_template(&repo.cwd, ".github/PULL_REQUEST_TEMPLATE/a.md", "first");
        write_template(&repo.cwd, ".github/PULL_REQUEST_TEMPLATE/b.md", "second");
        write_template(&repo.cwd, "PULL_REQUEST_TEMPLATE/fallback.md", "fallback");
        commit_templates(&repo.cwd);

        assert_eq!(detect_template(&repo.cwd, "HEAD").await, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_a_committed_template_symlink_escaping_the_repository() {
        use std::os::unix::fs::symlink;

        let repo = temp_repo();
        let outside = tempfile::tempdir().expect("outside");
        let outside_template = outside.path().join("secret.md");
        fs::write(&outside_template, "LOCAL_SECRET_SENTINEL").expect("secret");
        let escaped_template_path = Path::new(&repo.cwd).join(".github/pull_request_template.md");
        fs::create_dir_all(escaped_template_path.parent().expect("parent")).expect("parent");
        symlink(&outside_template, &escaped_template_path).expect("symlink");
        write_template(&repo.cwd, "pull_request_template.md", "safe template");
        commit_templates(&repo.cwd);

        let template = detect_template(&repo.cwd, "HEAD").await;
        assert_eq!(template.as_deref(), Some("safe template"));
        assert!(
            !template
                .as_deref()
                .unwrap_or("")
                .contains("LOCAL_SECRET_SENTINEL")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reads_the_committed_template_when_a_worktree_parent_is_replaced() {
        use std::os::unix::fs::symlink;

        let repo = temp_repo();
        let outside = tempfile::tempdir().expect("outside");
        let template_path = write_template(
            &repo.cwd,
            ".github/pull_request_template.md",
            "committed template",
        );
        commit_templates(&repo.cwd);
        write_template(
            &outside.path().to_string_lossy(),
            "pull_request_template.md",
            "LOCAL_SECRET_SENTINEL",
        );
        let template_directory = Path::new(&template_path).parent().expect("parent");
        fs::rename(
            template_directory,
            Path::new(&repo.cwd).join(".github-original"),
        )
        .expect("rename");
        symlink(outside.path(), template_directory).expect("symlink");

        let template = detect_template(&repo.cwd, "HEAD").await;
        assert_eq!(template.as_deref(), Some("committed template"));
        assert!(
            !template
                .as_deref()
                .unwrap_or("")
                .contains("LOCAL_SECRET_SENTINEL")
        );
    }

    #[tokio::test]
    async fn bounds_template_reads_and_marks_truncated_content() {
        let repo = temp_repo();
        let prefix = "a".repeat(8_000);
        write_template(
            &repo.cwd,
            ".github/pull_request_template.md",
            &format!("{prefix}SECRET_SENTINEL"),
        );
        commit_templates(&repo.cwd);

        let template = detect_template(&repo.cwd, "HEAD").await.expect("template");
        assert_eq!(template, format!("{prefix}\n\n[truncated]"));
        assert_eq!(template.matches(TRUNCATION_MARKER).count(), 1);
        assert!(!template.contains("SECRET_SENTINEL"));
    }

    async fn assert_mixed_case_template(relative_path: &str) {
        let repo = temp_repo();
        run_git(&repo.cwd, &["config", "grep.patternType", "fixed"]);
        run_git(&repo.cwd, &["config", "color.grep", "always"]);
        write_template(&repo.cwd, relative_path, "committed template");
        write_template(&repo.cwd, "nested/README.md", "project");
        let suffix = "a".repeat(180);
        for index in 0..600 {
            write_template(&repo.cwd, &format!("docs/{index}-{suffix}.md"), "guide");
        }
        commit_templates(&repo.cwd);
        write_template(&repo.cwd, relative_path, "uncommitted template");

        let nested = Path::new(&repo.cwd).join("nested");
        assert_eq!(
            detect_template(&nested.to_string_lossy(), "HEAD")
                .await
                .as_deref(),
            Some("committed template")
        );
    }

    #[tokio::test]
    async fn reads_committed_text_and_mixed_case_template_dot_github_pull_request_template_txt_from_a_subdirectory()
     {
        assert_mixed_case_template(".github/pull_request_template.txt").await;
    }

    #[tokio::test]
    async fn reads_committed_text_and_mixed_case_template_pull_request_template_txt_from_a_subdirectory()
     {
        assert_mixed_case_template("PULL_REQUEST_TEMPLATE.TXT").await;
    }

    #[tokio::test]
    async fn reads_committed_text_and_mixed_case_template_docs_mixed_case_md_from_a_subdirectory() {
        assert_mixed_case_template("docs/PuLl_ReQuEsT_TeMpLaTe.Md").await;
    }

    #[tokio::test]
    async fn reads_committed_text_and_mixed_case_template_directory_mixed_case_txt_from_a_subdirectory()
     {
        assert_mixed_case_template(".github/PULL_REQUEST_TEMPLATE/template.TxT").await;
    }

    #[tokio::test]
    async fn does_not_guess_between_markdown_and_text_directory_templates() {
        let repo = temp_repo();
        write_template(&repo.cwd, ".github/PULL_REQUEST_TEMPLATE/a.md", "markdown");
        write_template(&repo.cwd, ".github/PULL_REQUEST_TEMPLATE/b.TXT", "text");
        commit_templates(&repo.cwd);

        assert_eq!(detect_template(&repo.cwd, "HEAD").await, None);
    }
}
