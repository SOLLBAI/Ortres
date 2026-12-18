const SETTLED_REMARK_CHARS: usize = 200;

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}' | '\u{0020}' | '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

fn one_line(text: &str) -> String {
    // Remove <!-- ... --> non-greedy
    let mut result = String::new();
    let mut i = 0;
    let chars: Vec<char> = text.chars().collect();
    while i < chars.len() {
        if i + 3 < chars.len()
            && chars[i] == '<'
            && chars[i + 1] == '!'
            && chars[i + 2] == '-'
            && chars[i + 3] == '-'
        {
            // Find -->
            let mut j = i + 4;
            while j + 2 < chars.len() {
                if chars[j] == '-' && chars[j + 1] == '-' && chars[j + 2] == '>' {
                    j += 3;
                    break;
                }
                j += 1;
            }
            i = j;
        } else {
            result.push(chars[i]);
            i += 1;
        }
    }
    // Replace \s+ with space and trim
    let mut flat = String::new();
    let mut last_space = false;
    for c in result.chars() {
        if is_js_space(c) {
            if !last_space {
                flat.push(' ');
                last_space = true;
            }
        } else {
            flat.push(c);
            last_space = false;
        }
    }
    let trimmed = flat.trim().to_string();
    if trimmed.chars().count() > SETTLED_REMARK_CHARS {
        let truncated: String = trimmed.chars().take(SETTLED_REMARK_CHARS).collect();
        format!("{truncated}…")
    } else {
        trimmed
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewComment {
    pub body: String,
    pub author_login: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewThread {
    pub path: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<ReviewComment>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestActivity {
    pub review_threads: Vec<ReviewThread>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewGuideInput {
    pub number: u64,
    pub title: String,
    pub description: String,
    pub base_branch: String,
    pub base_commit: String,
    pub settled_review: String,
}

pub fn settled_review_summary(activity: &PullRequestActivity) -> String {
    activity
        .review_threads
        .iter()
        .filter(|t| t.is_resolved || t.is_outdated)
        .filter_map(|thread| {
            let opener = thread.comments.first()?;
            let who = opener
                .author_login
                .clone()
                .unwrap_or_else(|| "ghost".to_string());
            let state = if thread.is_resolved {
                "resolved"
            } else {
                "outdated"
            };
            Some(format!(
                "- {} ({}, {}): {}",
                thread.path,
                state,
                who,
                one_line(&opener.body)
            ))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn review_guide_input_from_pull_request(
    number: u64,
    title: String,
    description: String,
    base_branch: String,
    base_commit: String,
    activity: &PullRequestActivity,
) -> ReviewGuideInput {
    ReviewGuideInput {
        number,
        title,
        description,
        base_branch,
        base_commit,
        settled_review: settled_review_summary(activity),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_strips_comments_and_trims() {
        assert_eq!(one_line("hello <!-- comment --> world"), "hello world");
        assert_eq!(one_line("  a   b\n c  "), "a b c");
        let long = "x".repeat(250);
        let result = one_line(&long);
        assert_eq!(result.chars().count(), 201);
        assert!(result.ends_with('…'));
    }

    #[test]
    fn settled_summary_filters_and_formats() {
        let activity = PullRequestActivity {
            review_threads: vec![
                ReviewThread {
                    path: "src/lib.rs".to_string(),
                    is_resolved: true,
                    is_outdated: false,
                    comments: vec![ReviewComment {
                        body: "fix <!-- hidden --> this".to_string(),
                        author_login: Some("alice".to_string()),
                    }],
                },
                ReviewThread {
                    path: "src/main.rs".to_string(),
                    is_resolved: false,
                    is_outdated: false,
                    comments: vec![ReviewComment {
                        body: "open".to_string(),
                        author_login: None,
                    }],
                },
                ReviewThread {
                    path: "src/utils.rs".to_string(),
                    is_resolved: false,
                    is_outdated: true,
                    comments: vec![],
                },
            ],
        };
        let summary = settled_review_summary(&activity);
        assert_eq!(summary, "- src/lib.rs (resolved, alice): fix this");
    }

    #[test]
    fn review_guide_input() {
        let activity = PullRequestActivity {
            review_threads: vec![ReviewThread {
                path: "src/lib.rs".to_string(),
                is_resolved: true,
                is_outdated: false,
                comments: vec![ReviewComment {
                    body: "LGTM".to_string(),
                    author_login: Some("bob".to_string()),
                }],
            }],
        };
        let input = review_guide_input_from_pull_request(
            7,
            "Add feature".to_string(),
            "Body\n".to_string(),
            "main".to_string(),
            "abc123".to_string(),
            &activity,
        );
        assert_eq!(input.number, 7);
        assert_eq!(input.settled_review, "- src/lib.rs (resolved, bob): LGTM");
    }
}
