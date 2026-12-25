#![allow(dead_code)]

//! Port of `packages/source-control-azure-devops/src/server/azureDevOpsChangeRequestTemplate.ts`.

use std::sync::Arc;

use futures::future::BoxFuture;

/// Template search directories, in priority order.
pub const TEMPLATE_DIRECTORIES: &[&str] = &[".azuredevops", ".vsts", "docs", ""];
/// Maximum bytes read from the template blob.
pub const TEMPLATE_MAX_BYTES: usize = 8_000;
/// Maximum bytes read from each `ls-tree` listing.
pub const TREE_LIST_MAX_BYTES: usize = 100_000;
/// Marker appended when output was truncated.
pub const TRUNCATION_MARKER: &str = "[truncated]";

/// Argument of `executeGit` (`SourceControlHost`'s git execute).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecuteGitInput {
    pub operation: &'static str,
    pub cwd: String,
    pub args: Vec<String>,
    pub max_output_bytes: usize,
    pub append_truncation_marker: bool,
}

/// Result of `executeGit`; only the fields this file reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecuteGitResult {
    pub stdout: String,
    pub stdout_truncated: bool,
}

/// `ExecuteGit`: the host's git execute callback.
pub type ExecuteGit = Arc<
    dyn Fn(ExecuteGitInput) -> BoxFuture<'static, Result<ExecuteGitResult, String>> + Send + Sync,
>;

fn is_lower_hex(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
}

fn parse_listing_record(record: &str) -> Option<(&str, &str, &str, &str)> {
    // `<mode> <type> <object-id>\t<path>`
    let (meta, path) = record.split_once('\t')?;
    let mut parts = meta.split(' ');
    let mode = parts.next()?;
    let kind = parts.next()?;
    let object_id = parts.next()?;
    if parts.next().is_some() || path.is_empty() {
        return None;
    }
    if !(40..=64).contains(&object_id.len()) || !is_lower_hex(object_id.as_bytes()) {
        return None;
    }
    Some((mode, kind, object_id, path))
}

fn tree_entry(record: &str) -> Option<(&str, &str)> {
    let (mode, kind, object_id, path) = parse_listing_record(record)?;
    (mode == "040000" && kind == "tree").then_some((object_id, path))
}

fn blob_entry(record: &str) -> Option<(&str, &str)> {
    let (mode, kind, object_id, path) = parse_listing_record(record)?;
    (matches!(mode, "100644" | "100755") && kind == "blob").then_some((object_id, path))
}
fn is_template_name(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower == "pull_request_template.md" || lower == "pull_request_template.txt"
}

async fn detect_inner(
    cwd: &str,
    treeish: &str,
    execute_git: &ExecuteGit,
) -> Result<Option<String>, String> {
    // Inspect only the root and template directories; never recurse through the repository.
    let root = execute_git(ExecuteGitInput {
        operation: "azureDevOpsChangeRequestTemplate.listTemplates",
        cwd: cwd.to_string(),
        args: vec![
            "ls-tree".to_string(),
            "-z".to_string(),
            "--full-tree".to_string(),
            treeish.to_string(),
        ],
        max_output_bytes: TREE_LIST_MAX_BYTES,
        append_truncation_marker: true,
    })
    .await?;
    if root.stdout_truncated {
        return Ok(None);
    }

    let root_entries: Vec<&str> = root.stdout.split('\0').collect();
    let mut object_id: Option<String> = None;
    for directory in TEMPLATE_DIRECTORIES {
        let entries: Vec<String> = if !directory.is_empty() {
            let trees: Vec<&str> = root_entries
                .iter()
                .filter_map(|record| tree_entry(record))
                .filter(|(_, path)| path.to_lowercase() == *directory)
                .map(|(object_id, _)| object_id)
                .collect();
            let mut listed: Vec<String> = Vec::new();
            for tree in trees {
                let listing = execute_git(ExecuteGitInput {
                    operation: "azureDevOpsChangeRequestTemplate.listTemplates",
                    cwd: cwd.to_string(),
                    args: vec![
                        "ls-tree".to_string(),
                        "-z".to_string(),
                        "--full-tree".to_string(),
                        tree.to_string(),
                    ],
                    max_output_bytes: TREE_LIST_MAX_BYTES,
                    append_truncation_marker: true,
                })
                .await?;
                if listing.stdout_truncated {
                    return Ok(None);
                }
                listed.extend(listing.stdout.split('\0').map(str::to_string));
            }
            listed
        } else {
            root_entries
                .iter()
                .map(|entry| (*entry).to_string())
                .collect()
        };
        // Only regular committed blobs qualify, so symlinks never reach the host filesystem.
        object_id = entries
            .iter()
            .filter_map(|record| blob_entry(record))
            .find(|(_, path)| is_template_name(path))
            .map(|(object_id, _)| object_id.to_string());
        if object_id.is_some() {
            break;
        }
    }
    let Some(object_id) = object_id else {
        return Ok(None);
    };

    let blob = execute_git(ExecuteGitInput {
        operation: "azureDevOpsChangeRequestTemplate.readTemplate",
        cwd: cwd.to_string(),
        args: vec!["cat-file".to_string(), "blob".to_string(), object_id],
        max_output_bytes: TEMPLATE_MAX_BYTES,
        append_truncation_marker: true,
    })
    .await?;
    let template = blob.stdout.trim();
    if template.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        if blob.stdout_truncated && !template.ends_with(TRUNCATION_MARKER) {
            format!("{template}\n\n{TRUNCATION_MARKER}")
        } else {
            template.to_string()
        },
    ))
}

/// `detect`: the first Pull Request template under the known template directories, or `None`
/// when absent, empty, truncated while listing, or when `executeGit` fails.
pub async fn detect(cwd: &str, treeish: &str, execute_git: &ExecuteGit) -> Option<String> {
    detect_inner(cwd, treeish, execute_git)
        .await
        .unwrap_or(None)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Shadows the parent's: these scripts answer at once.
    type ExecuteGit =
        Arc<dyn Fn(ExecuteGitInput) -> Result<ExecuteGitResult, String> + Send + Sync>;

    fn detect(cwd: &str, treeish: &str, script: &ExecuteGit) -> Option<String> {
        let script = script.clone();
        let execute: super::ExecuteGit =
            Arc::new(move |input| Box::pin(std::future::ready(script(input))));
        futures::executor::block_on(super::detect(cwd, treeish, &execute))
    }
    use std::sync::Mutex;

    type Script = Arc<dyn Fn(&ExecuteGitInput) -> Result<ExecuteGitResult, String> + Send + Sync>;

    fn run(cwd: &str, treeish: &str, script: Script) -> Option<String> {
        let calls: Arc<Mutex<Vec<ExecuteGitInput>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let execute: ExecuteGit = Arc::new(move |input| {
            recorded.lock().unwrap().push(input.clone());
            script(&input)
        });
        detect(cwd, treeish, &execute)
    }

    fn blob(object_id: &str, path: &str) -> String {
        format!("100644 blob {object_id}\t{path}")
    }

    fn tree(object_id: &str, path: &str) -> String {
        format!("040000 tree {object_id}\t{path}")
    }

    #[test]
    fn reads_a_root_template_with_the_documented_limits() {
        let oid = "a".repeat(40);
        let calls: Arc<Mutex<Vec<ExecuteGitInput>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let root_oid = oid.clone();
        let execute: ExecuteGit = Arc::new(move |input| {
            recorded.lock().unwrap().push(input.clone());
            match input.args[0].as_str() {
                "ls-tree" => Ok(ExecuteGitResult {
                    stdout: format!(
                        "{}\0{}\0",
                        blob("b".repeat(40).as_str(), "README.md"),
                        blob(&root_oid, "pull_request_template.md")
                    ),
                    stdout_truncated: false,
                }),
                "cat-file" => Ok(ExecuteGitResult {
                    stdout: "  template body  \n".to_string(),
                    stdout_truncated: false,
                }),
                other => Err(format!("unexpected git command {other}")),
            }
        });
        assert_eq!(
            detect("C:/repo", "origin/main", &execute),
            Some("template body".to_string())
        );
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0].operation,
            "azureDevOpsChangeRequestTemplate.listTemplates"
        );
        assert_eq!(calls[0].cwd, "C:/repo");
        assert_eq!(
            calls[0].args,
            ["ls-tree", "-z", "--full-tree", "origin/main"]
        );
        assert_eq!(calls[0].max_output_bytes, TREE_LIST_MAX_BYTES);
        assert!(calls[0].append_truncation_marker);
        assert_eq!(
            calls[1].operation,
            "azureDevOpsChangeRequestTemplate.readTemplate"
        );
        assert_eq!(calls[1].args, ["cat-file", "blob", oid.as_str()]);
        assert_eq!(calls[1].max_output_bytes, TEMPLATE_MAX_BYTES);
        assert!(calls[1].append_truncation_marker);
    }

    #[test]
    fn searches_template_directories_in_priority_order() {
        let oid = "c".repeat(40);
        let execute: ExecuteGit = Arc::new(move |input| {
            if input.args[0] == "ls-tree" {
                if input.args.get(3).map(String::as_str) == Some("HEAD") {
                    Ok(ExecuteGitResult {
                        stdout: format!(
                            "{}\0{}\0{}\0{}\0",
                            blob(&"1".repeat(40), "pull_request_template.md"),
                            tree(&"d".repeat(40), ".vsts"),
                            tree(&"e".repeat(40), "docs"),
                            tree(&"f".repeat(40), ".azuredevops")
                        ),
                        stdout_truncated: false,
                    })
                } else if input.args.get(3).map(String::as_str)
                    == Some("ffffffffffffffffffffffffffffffffffffffff")
                {
                    Ok(ExecuteGitResult {
                        stdout: format!("{}\0", blob(&oid, "pull_request_template.txt")),
                        stdout_truncated: false,
                    })
                } else {
                    Ok(ExecuteGitResult {
                        stdout: String::new(),
                        stdout_truncated: false,
                    })
                }
            } else {
                Ok(ExecuteGitResult {
                    stdout: "from azuredevops".to_string(),
                    stdout_truncated: false,
                })
            }
        });
        assert_eq!(
            detect("repo", "HEAD", &execute),
            Some("from azuredevops".to_string())
        );
    }

    #[test]
    fn ignores_non_regular_entries_and_other_names() {
        let execute: ExecuteGit = Arc::new(|input| {
            if input.args[0] == "ls-tree" {
                Ok(ExecuteGitResult {
                    stdout: [
                        format!(
                            "120000 blob {}\t{}",
                            "a".repeat(40),
                            "pull_request_template.md"
                        ),
                        format!("100644 blob {}\t{}", "b".repeat(40), "other.md"),
                        format!(
                            "100755 blob {}\t{}",
                            "c".repeat(40),
                            "docs/pull_request_template.md"
                        ),
                    ]
                    .join("\0"),
                    stdout_truncated: false,
                })
            } else {
                Err("should not read a blob".to_string())
            }
        });
        assert_eq!(detect("repo", "HEAD", &execute), None);
    }

    #[test]
    fn returns_none_when_listing_or_template_is_truncated_or_empty() {
        let truncated_listing: ExecuteGit = Arc::new(|_| {
            Ok(ExecuteGitResult {
                stdout: String::new(),
                stdout_truncated: true,
            })
        });
        assert_eq!(detect("repo", "HEAD", &truncated_listing), None);

        let oid = "a".repeat(40);
        let template = |stdout: &str, truncated: bool| -> Option<String> {
            let text = stdout.to_string();
            let oid = oid.clone();
            let execute: ExecuteGit = Arc::new(move |input| {
                if input.args[0] == "ls-tree" {
                    Ok(ExecuteGitResult {
                        stdout: blob(&oid, "pull_request_template.md"),
                        stdout_truncated: false,
                    })
                } else {
                    Ok(ExecuteGitResult {
                        stdout: text.clone(),
                        stdout_truncated: truncated,
                    })
                }
            });
            detect("repo", "HEAD", &execute)
        };
        assert_eq!(template("   \n", false), None);
        assert_eq!(
            template("body", true),
            Some(format!("body\n\n{TRUNCATION_MARKER}"))
        );
        assert_eq!(
            template(&format!("body\n\n{TRUNCATION_MARKER}"), true),
            Some(format!("body\n\n{TRUNCATION_MARKER}"))
        );
    }

    #[test]
    fn git_errors_become_none_and_constants_match_ts() {
        let failing: ExecuteGit = Arc::new(|_| Err("git failed".to_string()));
        assert_eq!(detect("repo", "HEAD", &failing), None);
        assert_eq!(TEMPLATE_DIRECTORIES, [".azuredevops", ".vsts", "docs", ""]);
        assert_eq!(TEMPLATE_MAX_BYTES, 8_000);
        assert_eq!(TREE_LIST_MAX_BYTES, 100_000);
        assert_eq!(TRUNCATION_MARKER, "[truncated]");
    }
}
