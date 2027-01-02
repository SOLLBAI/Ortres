//! `review.getBranchCommits`, ported from `ReviewService.getBranchCommits` and
//! `getReviewBranchCommits` in `apps/server/src/vcs/GitVcsDriverCore.ts`. Node
//! fails with an error where this returns `None`, and then Node answers. Node's
//! repository and remote caches are read fresh here.

use crate::git::{capture, capture_truncating};
use crate::list_refs::{
    branch_name_from_head_ref, common_dir, default_branch_from_head_ref, has_project_vcs_config,
    parent_if_dot_git, probe, remote_names, sep, trim_ascii,
};
use ortres_fs::read_file::{is_plain_root, resolve_absolute};
use serde_json::{Value, json};
use std::time::Duration;

/// `REVIEW_BRANCH_COMMIT_LIMIT`, `REVIEW_BRANCH_SUBJECT_LIMIT` and
/// `REVIEW_BRANCH_COMMIT_MAX_OUTPUT_BYTES` in GitVcsDriverCore.ts.
const COMMIT_LIMIT: usize = 100;
const SUBJECT_LIMIT: usize = 300;
const LOG_MAX_OUTPUT: usize = 128 * 1024;
/// `DEFAULT_TIMEOUT_MS` and `DEFAULT_MAX_OUTPUT_BYTES`.
const LONG: Duration = Duration::from_secs(30);
const SHORT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: usize = 1_000_000;
/// `DEFAULT_BASE_BRANCH_CANDIDATES`.
const DEFAULT_CANDIDATES: [&str; 2] = ["main", "master"];

pub fn empty() -> Value {
    json!({ "commits": [], "truncated": false })
}

/// The answer for a cwd the workspace check already allowed.
pub async fn answer(git: &str, cwd: &str, base_ref: Option<&str>) -> Option<Value> {
    if !is_plain_root(cwd) || has_project_vcs_config(cwd) {
        return None;
    }
    let Some(layout) = probe(git, cwd).await? else {
        return Some(empty());
    };
    let git_common_dir = common_dir(cwd, &layout.common_dir_output);
    let root = resolve_absolute(&layout.toplevel.replace('/', &sep()));
    let git = Git { git, cwd: &root };
    let branch = Git { git: git.git, cwd }
        .stdout(&["symbolic-ref", "--quiet", "HEAD"], SHORT)
        .await?
        .and_then(|stdout| branch_name_from_head_ref(&stdout));
    let head = git
        .output(&["rev-parse", "--verify", "--quiet", "HEAD"], LONG)
        .await?;
    if !head.success {
        return (head.code == Some(1) && head.stderr.trim().is_empty()).then(empty);
    }
    let comparison = match (base_ref, &branch) {
        (Some(base_ref), _) => Some(git.explicit_comparison(base_ref).await?),
        (None, Some(branch)) => git.base_for_no_upstream(branch, &git_common_dir).await?,
        (None, None) => None,
    };
    let merge_base = match comparison {
        None => "HEAD".to_string(),
        Some(comparison) => {
            let output = git
                .output(
                    &["merge-base", "--end-of-options", &comparison, "HEAD"],
                    LONG,
                )
                .await?;
            let merge_base = output.stdout.trim();
            if !output.success || merge_base.is_empty() {
                return None;
            }
            merge_base.to_string()
        }
    };
    let max_count = format!("--max-count={}", COMMIT_LIMIT + 1);
    let range = format!("{merge_base}..HEAD");
    let log = capture_truncating(
        git.git,
        &[
            "-c",
            "i18n.logOutputEncoding=UTF-8",
            "log",
            "-z",
            "--no-notes",
            "--no-show-signature",
            "--format=%H%x00%s%x00%cI",
            &max_count,
            &range,
        ],
        &root,
        LONG,
        LOG_MAX_OUTPUT,
    )
    .await?;
    if !log.success {
        return None;
    }
    parse_log(&log.stdout, log.truncated)
}

struct Git<'a> {
    git: &'a str,
    cwd: &'a str,
}

impl Git<'_> {
    async fn output(&self, args: &[&str], timeout: Duration) -> Option<crate::git::GitOutput> {
        capture(self.git, args, self.cwd, &[], timeout, MAX_OUTPUT).await
    }

    /// Stdout of a run that exited 0, `Some(None)` for a non-zero exit.
    async fn stdout(&self, args: &[&str], timeout: Duration) -> Option<Option<String>> {
        let output = self.output(args, timeout).await?;
        Some(output.success.then_some(output.stdout))
    }

    async fn succeeds(&self, args: &[&str], timeout: Duration) -> Option<bool> {
        Some(self.output(args, timeout).await?.success)
    }

    /// `branchExists`.
    async fn branch_exists(&self, name: &str) -> Option<bool> {
        let full = format!("refs/heads/{name}");
        self.succeeds(&["show-ref", "--verify", "--quiet", &full], SHORT)
            .await
    }

    /// `remoteBranchExists`.
    async fn remote_branch_exists(&self, remote: &str, name: &str) -> Option<bool> {
        let full = format!("refs/remotes/{remote}/{name}");
        self.succeeds(&["show-ref", "--verify", "--quiet", &full], LONG)
            .await
    }

    /// `readConfigValue`: stdout is read whatever the exit code.
    async fn config_value(&self, key: &str) -> Option<Option<String>> {
        let output = self.output(&["config", "--get", key], LONG).await?;
        let value = trim_ascii(&output.stdout);
        Some((!value.is_empty()).then(|| value.to_string()))
    }

    /// `resolveComparisonBaseRef`, as its comparison ref.
    async fn comparison_base_ref(&self, base_ref: &str) -> Option<Option<String>> {
        let comparison =
            if base_ref.starts_with("refs/heads/") || base_ref.starts_with("refs/remotes/") {
                base_ref.to_string()
            } else if base_ref.contains('/') && !base_ref.starts_with("refs/") {
                format!("refs/remotes/{base_ref}")
            } else {
                return Some(None);
            };
        let exists = self
            .succeeds(&["show-ref", "--verify", "--quiet", &comparison], LONG)
            .await?;
        Some(exists.then_some(comparison))
    }

    /// `resolveReviewMergeBase` with an explicit base ref.
    async fn explicit_comparison(&self, base_ref: &str) -> Option<String> {
        if let Some(comparison) = self.comparison_base_ref(base_ref).await? {
            return Some(comparison);
        }
        Some(
            if !base_ref.starts_with("refs/") && self.branch_exists(base_ref).await? {
                format!("refs/heads/{base_ref}")
            } else {
                base_ref.to_string()
            },
        )
    }

    /// `resolveTrackedRemoteBaseRef`, as its comparison ref.
    async fn tracked_remote_base(&self, name: &str) -> Option<Option<String>> {
        let upstream = format!("{name}@{{upstream}}");
        let output = self
            .output(&["rev-parse", "--symbolic-full-name", &upstream], LONG)
            .await?;
        let comparison = trim_ascii(&output.stdout);
        Some(
            (output.success && comparison.starts_with("refs/remotes/"))
                .then(|| comparison.to_string()),
        )
    }

    /// `findPrimaryRemoteName`, with `hasAnyRemote` read through the common dir.
    async fn primary_remote(&self, git_common_dir: &str) -> Option<Option<String>> {
        let fetch_cwd = parent_if_dot_git(git_common_dir);
        let listed = Git {
            git: self.git,
            cwd: &fetch_cwd,
        }
        .stdout(&["--git-dir", git_common_dir, "remote"], LONG)
        .await?;
        if !listed.is_some_and(|stdout| !stdout.trim().is_empty()) {
            return Some(None);
        }
        if self
            .succeeds(&["remote", "get-url", "--", "origin"], LONG)
            .await?
        {
            return Some(Some("origin".to_string()));
        }
        // Node's failed listing reads as no primary remote.
        Some(
            self.stdout(&["remote"], LONG)
                .await?
                .and_then(|stdout| remote_names(&stdout).into_iter().next()),
        )
    }

    /// `resolveDefaultBranchName` without git dir arguments.
    async fn default_branch(&self, remote: &str) -> Option<Option<String>> {
        let head = format!("refs/remotes/{remote}/HEAD");
        let stdout = self
            .stdout(
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--symbolic-full-name",
                    &head,
                ],
                LONG,
            )
            .await?;
        Some(stdout.and_then(|stdout| default_branch_from_head_ref(&stdout, remote)))
    }

    /// `findBaseBranchForNoUpstream` with `allowRemoteOfCurrent`, as its comparison
    /// ref; the base ref it also names does not reach this answer.
    async fn base_for_no_upstream(
        &self,
        ref_name: &str,
        git_common_dir: &str,
    ) -> Option<Option<String>> {
        let configured_ref = self
            .config_value(&format!("branch.{ref_name}.t3-merge-base-ref"))
            .await?;
        let base = self
            .config_value(&format!("branch.{ref_name}.t3-merge-base"))
            .await?;
        let legacy = self
            .config_value(&format!("branch.{ref_name}.gh-merge-base"))
            .await?;
        if let Some(configured_ref) = configured_ref
            && (configured_ref.starts_with("refs/heads/")
                || configured_ref.starts_with("refs/remotes/"))
            && let Some(comparison) = self.comparison_base_ref(&configured_ref).await?
        {
            return Some(Some(comparison));
        }
        let configured = base.or(legacy).unwrap_or_default();
        let configured_base = self.comparison_base_ref(&configured).await?;
        if configured_base.is_some()
            && configured.contains('/')
            && !configured.starts_with("refs/")
            && self.branch_exists(&configured).await?
        {
            return Some(Some(format!("refs/heads/{configured}")));
        }
        if configured_base.is_some() {
            return Some(configured_base);
        }
        if !configured.is_empty()
            && configured != ref_name
            && let Some(tracked) = self.tracked_remote_base(&configured).await?
        {
            return Some(Some(tracked));
        }
        let primary = self.primary_remote(git_common_dir).await?;
        let remote_prefix = primary
            .as_deref()
            .filter(|remote| *remote != "origin")
            .map(|remote| format!("{remote}/"));
        for index in 0..2 + DEFAULT_CANDIDATES.len() {
            let candidate = match index {
                0 => Some(configured.clone()),
                1 => match &primary {
                    Some(remote) => self.default_branch(remote).await?,
                    None => None,
                },
                _ => DEFAULT_CANDIDATES
                    .get(index - 2)
                    .map(|name| (*name).to_string()),
            };
            let Some(candidate) = candidate.filter(|candidate| !candidate.is_empty()) else {
                continue;
            };
            let normalized = match candidate.strip_prefix("origin/") {
                Some(rest) => rest,
                None => remote_prefix
                    .as_deref()
                    .and_then(|prefix| candidate.strip_prefix(prefix))
                    .unwrap_or(&candidate),
            };
            if normalized.is_empty() {
                continue;
            }
            if normalized == ref_name {
                if let Some(tracked) = self.tracked_remote_base(ref_name).await? {
                    return Some(Some(tracked));
                }
                if let Some(remote) = &primary
                    && self.remote_branch_exists(remote, normalized).await?
                {
                    return Some(Some(format!("refs/remotes/{remote}/{normalized}")));
                }
                continue;
            }
            if let Some(remote) = &primary
                && self.remote_branch_exists(remote, normalized).await?
            {
                return Some(Some(format!("refs/remotes/{remote}/{normalized}")));
            }
            if self.branch_exists(normalized).await? {
                return Some(Some(format!("refs/heads/{normalized}")));
            }
        }
        Some(None)
    }
}

/// The commit list from `git log -z` output, as Node reads it. Non-UTF-8 subjects decode with
/// replacement characters instead of losing every commit.
pub fn parse_log(stdout: &[u8], truncated: bool) -> Option<Value> {
    let complete = if truncated {
        // Only fields a NUL ends are read, so the cut tail never reaches the answer.
        stdout
            .iter()
            .rposition(|byte| *byte == 0)
            .map_or(0, |index| index + 1)
    } else {
        if stdout.last().is_some_and(|byte| *byte != 0) {
            return None;
        }
        stdout.len()
    };
    let text = String::from_utf8_lossy(stdout.get(..complete)?);
    let fields: Vec<&str> = text.split('\0').collect();
    let complete_fields = fields.len() - 1;
    let mut commits = Vec::new();
    let mut index = 0;
    while index + 2 < complete_fields && commits.len() <= COMMIT_LIMIT {
        let (sha, subject, committed_at) = (fields[index], fields[index + 1], fields[index + 2]);
        if committed_at.is_empty() || !is_object_id(sha) {
            return None;
        }
        commits.push(json!({
            "sha": sha,
            "subject": utf16_prefix(subject, SUBJECT_LIMIT)?,
            "committedAt": committed_at,
        }));
        index += 3;
    }
    if truncated && commits.is_empty() {
        return None;
    }
    let more = commits.len() > COMMIT_LIMIT;
    commits.truncate(COMMIT_LIMIT);
    Some(json!({ "commits": commits, "truncated": truncated || more }))
}

/// `/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/i`.
fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// `text.slice(0, limit)` in UTF-16 units, cut at a character boundary so a surrogate pair at the
/// limit is left out rather than making the list unreadable.
fn utf16_prefix(text: &str, limit: usize) -> Option<&str> {
    let mut units = 0;
    for (offset, c) in text.char_indices() {
        let next = units + c.len_utf16();
        if next > limit {
            return Some(&text[..offset]);
        }
        units = next;
    }
    Some(text)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn record(sha: &str, subject: &str) -> String {
        format!("{sha}\0{subject}\x002026-12-16T13:36:13+07:00\0")
    }

    #[test]
    fn parses_log_records() {
        let out = format!("{}{}", record(SHA, "first"), record(SHA, ""));
        assert_eq!(
            parse_log(out.as_bytes(), false)
                .expect("parsed")
                .to_string(),
            format!(
                r#"{{"commits":[{{"sha":"{SHA}","subject":"first","committedAt":"2026-12-16T13:36:13+07:00"}},{{"sha":"{SHA}","subject":"","committedAt":"2026-12-16T13:36:13+07:00"}}],"truncated":false}}"#
            )
        );
        assert_eq!(parse_log(b"", false), Some(empty()));
        assert_eq!(parse_log(b"abc", false), None);
        assert_eq!(parse_log(record("xyz", "s").as_bytes(), false), None);
        assert_eq!(
            parse_log(format!("{SHA}\0s\0\0").as_bytes(), false),
            None,
            "an empty date is an error"
        );
        assert_eq!(parse_log(b"\xff\0s\0d\0", false), None);
    }

    #[test]
    fn caps_at_the_commit_limit() {
        let out = record(SHA, "s").repeat(COMMIT_LIMIT + 1);
        let value = parse_log(out.as_bytes(), false).expect("parsed");
        assert_eq!(
            value["commits"].as_array().map(Vec::len),
            Some(COMMIT_LIMIT)
        );
        assert_eq!(value["truncated"], json!(true));
        let out = record(SHA, "s").repeat(COMMIT_LIMIT);
        let value = parse_log(out.as_bytes(), false).expect("parsed");
        assert_eq!(value["truncated"], json!(false));
    }

    #[test]
    fn reads_only_complete_fields_of_a_cut_output() {
        let mut out = format!("{}{SHA}\0sub", record(SHA, "kept")).into_bytes();
        out.extend_from_slice(&[0xe2, 0x82]);
        let value = parse_log(&out, true).expect("parsed");
        assert_eq!(value["commits"].as_array().map(Vec::len), Some(1));
        assert_eq!(value["truncated"], json!(true));
        // A cut inside the first record leaves nothing, which Node reports as an error.
        assert_eq!(parse_log(format!("{SHA}\0s").as_bytes(), true), None);
        assert_eq!(parse_log(b"", true), None);
    }

    #[test]
    fn cuts_subjects_in_utf16_units() {
        let long = "a".repeat(SUBJECT_LIMIT + 5);
        assert_eq!(
            utf16_prefix(&long, SUBJECT_LIMIT),
            Some(&long[..SUBJECT_LIMIT])
        );
        let accented = "\u{e9}".repeat(SUBJECT_LIMIT + 1);
        assert_eq!(
            utf16_prefix(&accented, SUBJECT_LIMIT).map(|s| s.chars().count()),
            Some(SUBJECT_LIMIT)
        );
        let pair_at_end = format!("{}\u{1f600}", "a".repeat(SUBJECT_LIMIT - 2));
        assert_eq!(
            utf16_prefix(&pair_at_end, SUBJECT_LIMIT),
            Some(pair_at_end.as_str())
        );
        let split_pair = format!("{}\u{1f600}", "a".repeat(SUBJECT_LIMIT - 1));
        assert_eq!(
            utf16_prefix(&split_pair, SUBJECT_LIMIT),
            Some(&split_pair[..SUBJECT_LIMIT - 1])
        );
        let out = record(SHA, &split_pair);
        let parsed = parse_log(out.as_bytes(), false).expect("parsed");
        assert_eq!(
            parsed["commits"][0]["subject"]
                .as_str()
                .map(str::chars)
                .map(Iterator::count),
            Some(SUBJECT_LIMIT - 1)
        );

        let with_invalid = {
            let mut bytes = format!("{SHA}\0ok\x002026-12-16T13:36:13+07:00\0{SHA}\0").into_bytes();
            bytes.extend_from_slice(&[0xff, b'x']);
            bytes.extend_from_slice(b"\x002026-12-16T13:36:13+07:00\0");
            bytes
        };
        let parsed = parse_log(&with_invalid, false).expect("parsed");
        assert_eq!(parsed["commits"][0]["subject"], "ok");
        assert_eq!(parsed["commits"][1]["subject"], "\u{fffd}x");
    }

    #[test]
    fn checks_object_ids() {
        assert!(is_object_id(SHA));
        assert!(is_object_id(&SHA.to_uppercase()));
        assert!(is_object_id(&"a".repeat(64)));
        assert!(!is_object_id(&"a".repeat(41)));
        assert!(!is_object_id(&"g".repeat(40)));
    }
}
