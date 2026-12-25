#![allow(dead_code)]
//! GitLab merge request template detection, ported from
//! `packages/source-control-gitlab/src/server/gitLabChangeRequestTemplate.ts`.

pub const TEMPLATE_DIRECTORY: &str = ".gitlab/merge_request_templates";
pub const TEMPLATE_MAX_BYTES: usize = 8_000;
pub const TREE_LIST_MAX_BYTES: usize = 100_000;
pub const TRUNCATION_MARKER: &str = "[truncated]";

/// `ExecuteGit`: `SourceControlHost["Service"]["git"]["execute"]`.
/// Returns `(stdout, stdoutTruncated)`; `None` means the command failed.
#[allow(async_fn_in_trait)]
pub trait ExecuteGit: Send + Sync {
    async fn execute(
        &self,
        operation: &str,
        cwd: &str,
        args: &[&str],
        max_output_bytes: usize,
        append_truncation_marker: bool,
    ) -> Option<(String, bool)>;
}

fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

fn parse_tree_record(record: &str) -> Option<(&str, &str)> {
    let rest = record
        .strip_prefix("100644 blob ")
        .or_else(|| record.strip_prefix("100755 blob "))?;
    let (object_id, path) = rest.split_once('\t')?;
    if !(40..=64).contains(&object_id.len())
        || !object_id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    if path.is_empty()
        || path
            .chars()
            .any(|ch| matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
    {
        return None;
    }
    Some((object_id, path))
}

/// `detect`.
pub async fn detect<G: ExecuteGit>(cwd: &str, treeish: &str, execute_git: &G) -> Option<String> {
    // Read committed regular blobs so symlinks never reach the host filesystem.
    let listing_args = [
        "ls-tree",
        "-z",
        "--full-tree",
        treeish,
        "--",
        ".gitlab/merge_request_templates/",
    ];
    let (listing, listing_truncated) = execute_git
        .execute(
            "gitLabChangeRequestTemplate.listTemplates",
            cwd,
            &listing_args,
            TREE_LIST_MAX_BYTES,
            true,
        )
        .await?;
    if listing_truncated {
        return None;
    }

    let default_path = format!("{TEMPLATE_DIRECTORY}/default.md");
    let object_id = listing.split('\0').find_map(|record| {
        let (object_id, path) = parse_tree_record(record)?;
        (path.to_lowercase() == default_path).then(|| object_id.to_owned())
    })?;

    let (blob_stdout, blob_truncated) = execute_git
        .execute(
            "gitLabChangeRequestTemplate.readTemplate",
            cwd,
            &["cat-file", "blob", &object_id],
            TEMPLATE_MAX_BYTES,
            true,
        )
        .await?;
    let template = js_trim(&blob_stdout);
    if template.is_empty() {
        return None;
    }
    Some(
        if blob_truncated && !template.ends_with(TRUNCATION_MARKER) {
            format!("{template}\n\n{TRUNCATION_MARKER}")
        } else {
            template.to_owned()
        },
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Call {
        operation: String,
        cwd: String,
        args: Vec<String>,
        max_output_bytes: usize,
        append_truncation_marker: bool,
    }

    struct MockGit {
        calls: Mutex<Vec<Call>>,
        responses: Mutex<VecDeque<Option<(String, bool)>>>,
    }

    impl MockGit {
        fn new(responses: Vec<Option<(String, bool)>>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                responses: Mutex::new(responses.into()),
            }
        }

        fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl ExecuteGit for MockGit {
        async fn execute(
            &self,
            operation: &str,
            cwd: &str,
            args: &[&str],
            max_output_bytes: usize,
            append_truncation_marker: bool,
        ) -> Option<(String, bool)> {
            self.calls.lock().unwrap().push(Call {
                operation: operation.to_owned(),
                cwd: cwd.to_owned(),
                args: args.iter().map(|arg| (*arg).to_owned()).collect(),
                max_output_bytes,
                append_truncation_marker,
            });
            self.responses.lock().unwrap().pop_front().flatten()
        }
    }

    const OID: &str = "0123456789abcdef0123456789abcdef01234567";

    fn listing(records: &[&str]) -> String {
        let mut out = records.join("\0");
        out.push('\0');
        out
    }

    #[tokio::test]
    async fn returns_the_default_template_with_the_expected_git_calls() {
        let listing = listing(&[&format!(
            "100644 blob {OID}\t.gitlab/merge_request_templates/default.md"
        )]);
        let git = MockGit::new(vec![
            Some((listing, false)),
            Some(("  Hello template\n".to_owned(), false)),
        ]);
        assert_eq!(
            detect("/repo", "HEAD", &git).await,
            Some("Hello template".to_owned())
        );
        let calls = git.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0],
            Call {
                operation: "gitLabChangeRequestTemplate.listTemplates".to_owned(),
                cwd: "/repo".to_owned(),
                args: vec![
                    "ls-tree".to_owned(),
                    "-z".to_owned(),
                    "--full-tree".to_owned(),
                    "HEAD".to_owned(),
                    "--".to_owned(),
                    ".gitlab/merge_request_templates/".to_owned(),
                ],
                max_output_bytes: TREE_LIST_MAX_BYTES,
                append_truncation_marker: true,
            }
        );
        assert_eq!(
            calls[1],
            Call {
                operation: "gitLabChangeRequestTemplate.readTemplate".to_owned(),
                cwd: "/repo".to_owned(),
                args: vec!["cat-file".to_owned(), "blob".to_owned(), OID.to_owned()],
                max_output_bytes: TEMPLATE_MAX_BYTES,
                append_truncation_marker: true,
            }
        );
    }

    #[tokio::test]
    async fn matches_executable_blobs_and_case_insensitive_paths() {
        let listing = listing(&[&format!(
            "100755 blob {OID}\t.gitlab/merge_request_templates/Default.MD"
        )]);
        let git = MockGit::new(vec![
            Some((listing, false)),
            Some(("template".to_owned(), false)),
        ]);
        assert_eq!(
            detect("/repo", "HEAD", &git).await,
            Some("template".to_owned())
        );
    }

    #[tokio::test]
    async fn truncated_listing_returns_none_without_reading() {
        let git = MockGit::new(vec![Some((listing(&[]), true))]);
        assert_eq!(detect("/repo", "HEAD", &git).await, None);
        assert_eq!(git.calls().len(), 1);
    }

    #[tokio::test]
    async fn missing_or_malformed_default_entries_return_none() {
        let cases = [
            listing(&[]),
            listing(&[&format!(
                "100644 blob {OID}\t.gitlab/merge_request_templates/other.md"
            )]),
            listing(&[&format!(
                "100644 blob {}\t.gitlab/merge_request_templates/default.md",
                "a".repeat(39)
            )]),
            listing(&[&format!(
                "100644 blob {}\t.gitlab/merge_request_templates/default.md",
                "A".repeat(40)
            )]),
            listing(&[
                "100644 tree 0123456789abcdef0123456789abcdef01234567\t.gitlab/merge_request_templates/default.md",
            ]),
            listing(&[&format!("100644 blob {OID}\t")]),
            listing(&[&format!(
                "040000 blob {OID}\t.gitlab/merge_request_templates/default.md"
            )]),
        ];
        for listing in cases {
            let git = MockGit::new(vec![Some((listing, false))]);
            assert_eq!(detect("/repo", "HEAD", &git).await, None);
            assert_eq!(git.calls().len(), 1);
        }
    }

    #[tokio::test]
    async fn git_failures_return_none() {
        let git = MockGit::new(vec![None]);
        assert_eq!(detect("/repo", "HEAD", &git).await, None);
        let listing = listing(&[&format!(
            "100644 blob {OID}\t.gitlab/merge_request_templates/default.md"
        )]);
        let git = MockGit::new(vec![Some((listing, false)), None]);
        assert_eq!(detect("/repo", "HEAD", &git).await, None);
    }

    #[tokio::test]
    async fn blank_template_returns_none() {
        let listing = listing(&[&format!(
            "100644 blob {OID}\t.gitlab/merge_request_templates/default.md"
        )]);
        for blob in ["", "  \n\t"] {
            let git = MockGit::new(vec![
                Some((listing.clone(), false)),
                Some((blob.to_owned(), false)),
            ]);
            assert_eq!(detect("/repo", "HEAD", &git).await, None);
        }
    }

    #[tokio::test]
    async fn truncated_template_gets_one_marker() {
        let listing = listing(&[&format!(
            "100644 blob {OID}\t.gitlab/merge_request_templates/default.md"
        )]);
        let git = MockGit::new(vec![
            Some((listing.clone(), false)),
            Some(("  body  ".to_owned(), true)),
        ]);
        assert_eq!(
            detect("/repo", "HEAD", &git).await,
            Some("body\n\n[truncated]".to_owned())
        );
        let git = MockGit::new(vec![
            Some((listing, false)),
            Some(("body\n[truncated]  ".to_owned(), true)),
        ]);
        assert_eq!(
            detect("/repo", "HEAD", &git).await,
            Some("body\n[truncated]".to_owned())
        );
    }
}
