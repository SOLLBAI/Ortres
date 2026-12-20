#![allow(dead_code)]

//! Port of `apps/server/src/pullRequest/pullRequestReviewPosition.ts`: find where a line of a
//! file sits in a unified patch so review comments can be anchored to the right diff side.

use serde::{Deserialize, Serialize};

use super::pull_request_review_guide_normalize::{header_path, parse_hunk_header};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewLineSide {
    New,
    Old,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestDiffSide {
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum PullRequestReviewPosition {
    Added {
        #[serde(rename = "newLine")]
        new_line: i64,
    },
    Deleted {
        #[serde(rename = "oldLine")]
        old_line: i64,
    },
    Context {
        #[serde(rename = "oldLine")]
        old_line: i64,
        #[serde(rename = "newLine")]
        new_line: i64,
        side: PullRequestDiffSide,
    },
}

pub fn review_position_in_patch(
    patch: &str,
    path: &str,
    line: i64,
    side: ReviewLineSide,
) -> Option<PullRequestReviewPosition> {
    let mut old_path: Option<String> = None;
    let mut in_file = false;
    let mut in_hunks = false;
    let mut old_line: i64 = 0;
    let mut new_line: i64 = 0;
    for text in patch.split('\n') {
        if text.starts_with("diff --git ") {
            old_path = None;
            in_file = false;
            in_hunks = false;
        } else if !in_hunks && text.starts_with("--- ") {
            old_path = header_path(text, "a/");
        } else if !in_hunks && text.starts_with("+++ ") {
            in_file = header_path(text, "b/").or(old_path.clone()).as_deref() == Some(path);
        } else if text.starts_with("@@") {
            let Some(header) = parse_hunk_header(text) else {
                continue;
            };
            in_hunks = true;
            old_line = header.old_start.parse::<i64>().ok()?;
            new_line = header.new_start.parse::<i64>().ok()?;
        } else if in_file && in_hunks {
            if text.starts_with('+') {
                if side == ReviewLineSide::New && new_line == line {
                    return Some(PullRequestReviewPosition::Added { new_line });
                }
                new_line += 1;
            } else if text.starts_with('-') {
                if side == ReviewLineSide::Old && old_line == line {
                    return Some(PullRequestReviewPosition::Deleted { old_line });
                }
                old_line += 1;
            } else if text.starts_with(' ')
                && (if side == ReviewLineSide::New {
                    new_line
                } else {
                    old_line
                }) == line
            {
                return Some(PullRequestReviewPosition::Context {
                    old_line,
                    new_line,
                    side: if side == ReviewLineSide::New {
                        PullRequestDiffSide::Right
                    } else {
                        PullRequestDiffSide::Left
                    },
                });
            } else if text.starts_with(' ') {
                old_line += 1;
                new_line += 1;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "diff --git a/src/a.ts b/src/a.ts\n--- a/src/a.ts\n+++ b/src/a.ts\n@@ -10,3 +10,3 @@ function a() {\n kept\n-removed\n+added\n also kept\ndiff --git a/gone.ts b/gone.ts\n--- a/gone.ts\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\ndiff --git a/other.ts b/other.ts\n--- a/other.ts\n+++ b/other.ts\n@@ -1 +1,2 @@\n first\n+++ b/src/a.ts\n@@ -20 +21 @@\n later";

    #[test]
    fn places_an_added_line() {
        assert_eq!(
            review_position_in_patch(PATCH, "src/a.ts", 11, ReviewLineSide::New),
            Some(PullRequestReviewPosition::Added { new_line: 11 })
        );
    }

    #[test]
    fn places_a_removed_line() {
        assert_eq!(
            review_position_in_patch(PATCH, "src/a.ts", 11, ReviewLineSide::Old),
            Some(PullRequestReviewPosition::Deleted { old_line: 11 })
        );
    }

    #[test]
    fn places_kept_lines_from_head_and_base_numbers() {
        assert_eq!(
            review_position_in_patch(PATCH, "src/a.ts", 12, ReviewLineSide::New),
            Some(PullRequestReviewPosition::Context {
                old_line: 12,
                new_line: 12,
                side: PullRequestDiffSide::Right,
            })
        );
        assert_eq!(
            review_position_in_patch(PATCH, "src/a.ts", 10, ReviewLineSide::Old),
            Some(PullRequestReviewPosition::Context {
                old_line: 10,
                new_line: 10,
                side: PullRequestDiffSide::Left,
            })
        );
    }

    #[test]
    fn places_a_deleted_files_line() {
        assert_eq!(
            review_position_in_patch(PATCH, "gone.ts", 1, ReviewLineSide::Old),
            Some(PullRequestReviewPosition::Deleted { old_line: 1 })
        );
    }

    #[test]
    fn ignores_lines_outside_hunks_missing_files_and_header_like_source() {
        assert_eq!(
            review_position_in_patch(PATCH, "src/a.ts", 30, ReviewLineSide::New),
            None
        );
        assert_eq!(
            review_position_in_patch(PATCH, "src/a.ts", 21, ReviewLineSide::New),
            None
        );
        assert_eq!(
            review_position_in_patch(PATCH, "src/b.ts", 11, ReviewLineSide::New),
            None
        );
    }
}
