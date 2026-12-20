#![allow(dead_code)]

//! Port of the pull-request files patch decoders from
//! `packages/source-control-github/src/server/gitHubPullRequestJson.ts`.

use std::fmt;

use ortres_shared::git_patch_path::quote_git_patch_path;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::server_pull_request_provider::PullRequestOmittedFileStat;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeFailure {
    message: String,
}

impl DecodeFailure {
    fn invalid_json(error: serde_json::Error) -> Self {
        Self {
            message: format!("invalid JSON: {error}"),
        }
    }

    fn expected(shape: &str) -> Self {
        Self {
            message: format!("expected {shape}"),
        }
    }
}

impl fmt::Display for DecodeFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for DecodeFailure {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubPullRequestFilesPatch {
    pub patch: String,
    pub truncated: bool,
    pub raw_count: usize,
    pub omitted_file_stats: Vec<PullRequestOmittedFileStat>,
}

struct RawPullRequestFile {
    filename: String,
    status: Option<String>,
    previous_filename: Option<String>,
    patch: Option<String>,
    additions: Option<i64>,
    deletions: Option<i64>,
}

fn json_integer(value: &Value) -> Option<i64> {
    let Value::Number(number) = value else {
        return None;
    };
    if let Some(integer) = number.as_i64() {
        return Some(integer);
    }
    if let Some(integer) = number.as_u64() {
        return i64::try_from(integer).ok();
    }
    let float = number.as_f64()?;
    let lower = i64::MIN as f64;
    let upper = -(i64::MIN as f64);
    (float.is_finite() && float.fract() == 0.0 && float >= lower && float < upper)
        .then_some(float as i64)
}

fn optional_string(object: &Map<String, Value>, key: &str) -> Result<Option<String>, ()> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(()),
    }
}

fn optional_integer(object: &Map<String, Value>, key: &str) -> Result<Option<i64>, ()> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => json_integer(value).map(Some).ok_or(()),
    }
}

fn decode_file_entry(entry: &Value) -> Option<RawPullRequestFile> {
    let Value::Object(object) = entry else {
        return None;
    };
    let filename = match object.get("filename") {
        Some(Value::String(filename)) => filename.clone(),
        _ => return None,
    };
    Some(RawPullRequestFile {
        filename,
        status: optional_string(object, "status").ok()?,
        previous_filename: optional_string(object, "previous_filename").ok()?,
        patch: optional_string(object, "patch").ok()?,
        additions: optional_integer(object, "additions").ok()?,
        deletions: optional_integer(object, "deletions").ok()?,
    })
}

fn to_files_patch(entries: &[Value]) -> GitHubPullRequestFilesPatch {
    let mut sections: Vec<String> = Vec::new();
    let mut omitted_file_stats: Vec<PullRequestOmittedFileStat> = Vec::new();
    let mut truncated = false;

    for entry in entries {
        let Some(file) = decode_file_entry(entry) else {
            continue;
        };
        let hunks = file.patch.unwrap_or_default();
        let status = file
            .status
            .as_deref()
            .map(|status| js_trim(status).to_lowercase());
        let additions = file.additions.unwrap_or(0);
        let deletions = file.deletions.unwrap_or(0);
        let changed_lines = i128::from(additions) + i128::from(deletions);

        if hunks.is_empty() && changed_lines > 0 {
            truncated = true;
            omitted_file_stats.push(PullRequestOmittedFileStat {
                path: file.filename.clone(),
                additions,
                deletions,
            });
        }

        let old_path = if status.as_deref() == Some("renamed") {
            file.previous_filename
                .as_deref()
                .filter(|path| !path.is_empty())
                .unwrap_or(&file.filename)
                .to_owned()
        } else {
            file.filename.clone()
        };
        let old_token = quote_git_patch_path(&format!("a/{old_path}"));
        let new_token = quote_git_patch_path(&format!("b/{}", file.filename));
        let mut lines = vec![format!("diff --git {old_token} {new_token}")];

        match status.as_deref() {
            Some("added") => lines.push("new file mode 100644".to_owned()),
            Some("removed") => lines.push("deleted file mode 100644".to_owned()),
            Some("renamed") => {
                let similarity = if !hunks.is_empty() || changed_lines > 0 {
                    0
                } else {
                    100
                };
                lines.push(format!("similarity index {similarity}%"));
                lines.push(format!("rename from {}", quote_git_patch_path(&old_path)));
                lines.push(format!(
                    "rename to {}",
                    quote_git_patch_path(&file.filename)
                ));
            }
            _ => {}
        }

        lines.push(format!(
            "--- {}",
            if status.as_deref() == Some("added") {
                "/dev/null".to_owned()
            } else {
                old_token
            }
        ));
        lines.push(format!(
            "+++ {}",
            if status.as_deref() == Some("removed") {
                "/dev/null".to_owned()
            } else {
                new_token
            }
        ));

        let header = lines.join("\n");
        if hunks.is_empty() {
            sections.push(format!("{header}\n"));
        } else if hunks.ends_with('\n') {
            sections.push(format!("{header}\n{hunks}"));
        } else {
            sections.push(format!("{header}\n{hunks}\n"));
        }
    }

    GitHubPullRequestFilesPatch {
        patch: sections.concat(),
        truncated,
        raw_count: entries.len(),
        omitted_file_stats,
    }
}

fn decode_json(raw: &str) -> Result<Value, DecodeFailure> {
    serde_json::from_str(raw).map_err(DecodeFailure::invalid_json)
}

/// `decodePullRequestFilesJson`.
pub fn decode_pull_request_files_json(
    raw: &str,
) -> Result<GitHubPullRequestFilesPatch, DecodeFailure> {
    let value = decode_json(raw)?;
    let Value::Array(entries) = value else {
        return Err(DecodeFailure::expected("an array"));
    };
    Ok(to_files_patch(&entries))
}

/// `decodeCommitFilesJson`.
pub fn decode_commit_files_json(raw: &str) -> Result<GitHubPullRequestFilesPatch, DecodeFailure> {
    let value = decode_json(raw)?;
    let Value::Object(mut object) = value else {
        return Err(DecodeFailure::expected("an object"));
    };
    let entries = match object.remove("files") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(entries)) => entries,
        Some(_) => return Err(DecodeFailure::expected("an array or null for files")),
    };
    Ok(to_files_patch(&entries))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn pull_request_files_preserve_spaces_and_literal_backslashes_in_rename_paths() {
        let raw = serde_json::json!([{
            "previous_filename": r" old\name.ts ",
            "filename": r" new\name.ts ",
            "status": "renamed",
        }])
        .to_string();
        let result = decode_pull_request_files_json(&raw);
        assert!(result.is_ok());
        let result = match result {
            Ok(result) => result,
            Err(_) => return,
        };

        assert_eq!(
            result.patch,
            [
                r#"diff --git "a/ old\\name.ts " "b/ new\\name.ts ""#,
                "similarity index 100%",
                r#"rename from " old\\name.ts ""#,
                r#"rename to " new\\name.ts ""#,
                r#"--- "a/ old\\name.ts ""#,
                r#"+++ "b/ new\\name.ts ""#,
                "",
            ]
            .join("\n")
        );
        assert!(!result.truncated);
        assert_eq!(result.raw_count, 1);
        assert_eq!(result.omitted_file_stats, Vec::new());
    }

    #[test]
    fn pull_request_files_point_added_left_and_removed_right_at_dev_null() {
        let raw = serde_json::json!([
            {
                "filename": "src/new.ts",
                "status": "added",
                "patch": "@@ -0,0 +1 @@\n+hello",
            },
            {
                "filename": "src/gone.ts",
                "status": "removed",
                "patch": "@@ -1 +0,0 @@\n-bye",
            },
        ])
        .to_string();
        let result = decode_pull_request_files_json(&raw);
        assert!(result.is_ok());
        let result = match result {
            Ok(result) => result,
            Err(_) => return,
        };

        assert_eq!(
            result.patch,
            [
                "diff --git a/src/new.ts b/src/new.ts",
                "new file mode 100644",
                "--- /dev/null",
                "+++ b/src/new.ts",
                "@@ -0,0 +1 @@",
                "+hello",
                "diff --git a/src/gone.ts b/src/gone.ts",
                "deleted file mode 100644",
                "--- a/src/gone.ts",
                "+++ /dev/null",
                "@@ -1 +0,0 @@",
                "-bye",
                "",
            ]
            .join("\n")
        );
        assert!(!result.truncated);
        assert_eq!(result.raw_count, 2);
    }

    #[test]
    fn pull_request_files_name_both_rename_paths_and_count_hunks_against_old_path() {
        let raw = serde_json::json!([{
            "filename": "src/new.ts",
            "status": "renamed",
            "previous_filename": "src/old.ts",
            "patch": "@@ -1 +1 @@\n-old\n+new",
        }])
        .to_string();
        let result = decode_pull_request_files_json(&raw);
        assert!(result.is_ok());
        let result = match result {
            Ok(result) => result,
            Err(_) => return,
        };

        assert_eq!(
            result.patch,
            [
                "diff --git a/src/old.ts b/src/new.ts",
                "similarity index 0%",
                "rename from src/old.ts",
                "rename to src/new.ts",
                "--- a/src/old.ts",
                "+++ b/src/new.ts",
                "@@ -1 +1 @@",
                "-old",
                "+new",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn pull_request_files_list_hunkless_files_and_report_withheld_stats() {
        let raw = serde_json::json!([
            {
                "filename": "logo.png",
                "status": "modified",
                "additions": 4,
                "deletions": 2,
            },
            {
                "filename": "src/app.ts",
                "status": "modified",
                "additions": 1,
                "deletions": 1,
                "patch": "@@ -1 +1 @@\n-old\n+new",
            },
        ])
        .to_string();
        let result = decode_pull_request_files_json(&raw);
        assert!(result.is_ok());
        let result = match result {
            Ok(result) => result,
            Err(_) => return,
        };

        assert!(result.patch.contains("diff --git a/logo.png b/logo.png"));
        assert!(
            result
                .patch
                .contains("diff --git a/src/app.ts b/src/app.ts")
        );
        assert!(result.truncated);
        assert_eq!(result.raw_count, 2);
        assert_eq!(
            result.omitted_file_stats,
            vec![PullRequestOmittedFileStat {
                path: "logo.png".to_owned(),
                additions: 4,
                deletions: 2,
            }]
        );
    }

    #[test]
    fn pull_request_files_skip_invalid_entries_but_count_them_in_raw_count() {
        let raw = serde_json::json!([
            { "filename": "src/valid.ts", "patch": "@@ -1 +1 @@\n-old\n+new" },
            { "status": "modified" },
            { "filename": "src/bad.ts", "additions": "four" },
            { "filename": "src/also-bad.ts", "status": 4 },
            null,
        ])
        .to_string();
        let result = decode_pull_request_files_json(&raw);
        assert!(result.is_ok());
        let result = match result {
            Ok(result) => result,
            Err(_) => return,
        };

        assert_eq!(
            result.patch,
            [
                "diff --git a/src/valid.ts b/src/valid.ts",
                "--- a/src/valid.ts",
                "+++ b/src/valid.ts",
                "@@ -1 +1 @@",
                "-old",
                "+new",
                "",
            ]
            .join("\n")
        );
        assert_eq!(result.raw_count, 5);
        assert!(!result.truncated);
    }

    #[test]
    fn pull_request_files_reject_invalid_json_and_non_arrays() {
        assert!(decode_pull_request_files_json("{").is_err());
        assert!(decode_pull_request_files_json("{}").is_err());
    }

    #[test]
    fn commit_files_decode_files_or_empty_for_null_and_missing() {
        let raw = serde_json::json!({
            "files": [{
                "filename": "src/app.ts",
                "status": "added",
                "patch": "@@ -0,0 +1 @@\n+hello",
            }],
            "extra": true,
        })
        .to_string();
        let result = decode_commit_files_json(&raw);
        assert!(result.is_ok());
        let result = match result {
            Ok(result) => result,
            Err(_) => return,
        };
        assert_eq!(
            result.patch,
            [
                "diff --git a/src/app.ts b/src/app.ts",
                "new file mode 100644",
                "--- /dev/null",
                "+++ b/src/app.ts",
                "@@ -0,0 +1 @@",
                "+hello",
                "",
            ]
            .join("\n")
        );
        assert_eq!(result.raw_count, 1);

        for raw in ["{}", r#"{"files":null}"#] {
            let result = decode_commit_files_json(raw);
            assert!(result.is_ok());
            let result = match result {
                Ok(result) => result,
                Err(_) => continue,
            };
            assert_eq!(result.patch, "");
            assert_eq!(result.raw_count, 0);
            assert!(!result.truncated);
            assert_eq!(result.omitted_file_stats, Vec::new());
        }
    }

    #[test]
    fn commit_files_reject_invalid_json_and_shapes() {
        assert!(decode_commit_files_json("{").is_err());
        assert!(decode_commit_files_json("[]").is_err());
        assert!(decode_commit_files_json(r#"{"files":{}}"#).is_err());
    }
}
