#![allow(dead_code)]

//! Port of `apps/server/src/pullRequest/pullRequestChangeBreakdown.ts`.

use ortres_shared::changed_file_kind::summarize_changed_files;
use serde_json::Value;

use crate::server_pull_request_provider::provider_diff_file_contents::ProviderFileStats;

/// `toChangeBreakdown`: null when the host listed only some of the files.
pub fn to_change_breakdown(stats: &ProviderFileStats) -> Value {
    if stats.truncated {
        return Value::Null;
    }
    let files: Vec<(&str, i64, i64)> = stats
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.additions, file.deletions))
        .collect();
    summarize_changed_files(&files)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::server_pull_request_provider::provider_diff_file_contents::ProviderFileStat;

    #[test]
    fn summarizes_only_a_complete_file_list() {
        let mut stats = ProviderFileStats {
            files: vec![ProviderFileStat {
                path: "src/a.ts".to_owned(),
                additions: 3,
                deletions: 1,
            }],
            truncated: false,
        };
        assert_eq!(
            to_change_breakdown(&stats),
            summarize_changed_files(&[("src/a.ts", 3, 1)])
        );
        stats.truncated = true;
        assert_eq!(to_change_breakdown(&stats), Value::Null);
    }
}
