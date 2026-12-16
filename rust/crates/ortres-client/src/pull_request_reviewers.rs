use std::collections::HashSet;

/// `PullRequestReviewerKind`: "user" | "team".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PullRequestReviewerKind {
    User,
    Team,
}

/// `PullRequestReviewerCandidate` (the `PullRequestActor` fields plus its own).
#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestReviewerCandidate {
    /// TS `isBot`.
    pub is_bot: Option<bool>,
    pub login: String,
    pub name: Option<String>,
    /// TS `avatarUrl`.
    pub avatar_url: Option<String>,
    pub id: String,
    pub kind: PullRequestReviewerKind,
    /// TS `isRequested`.
    pub is_requested: bool,
}

/// `PullRequestReviewerCandidateList`.
#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestReviewerCandidateList {
    pub candidates: Vec<PullRequestReviewerCandidate>,
    pub truncated: bool,
}

/// `ReviewerSearchInput`.
#[derive(Debug, Clone, Copy)]
pub struct ReviewerSearchInput<'a> {
    pub loaded: Option<&'a PullRequestReviewerCandidateList>,
    pub searchable: bool,
    pub query: &'a str,
    /// TS `debouncedQuery`.
    pub debounced_query: &'a str,
}

/// The `search` field of `reviewerCandidateView`'s input.
#[derive(Debug, Clone, Copy)]
pub struct ReviewerSearchState<'a> {
    pub data: Option<&'a PullRequestReviewerCandidateList>,
    /// TS `isPending`.
    pub is_pending: bool,
    pub error: Option<&'a str>,
}

/// `ReviewerTruncation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewerTruncation {
    Unsearchable,
    Searchable,
    SearchFailed,
    SearchTruncated,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewerCandidateView {
    pub candidates: Vec<PullRequestReviewerCandidate>,
    /// TS `searchPending`.
    pub search_pending: bool,
    /// TS `searchError`.
    pub search_error: Option<String>,
    pub truncation: Option<ReviewerTruncation>,
}

fn js_trim(s: &str) -> String {
    // JS trim: whitespace where (c.is_whitespace() && c != \u{85}) || c == FEFF
    let chars: Vec<char> = s.chars().collect();
    let mut start = 0;
    while start < chars.len() {
        let c = chars[start];
        if (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}' {
            start += 1;
        } else {
            break;
        }
    }
    let mut end = chars.len();
    while end > start {
        let c = chars[end - 1];
        if (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}' {
            end -= 1;
        } else {
            break;
        }
    }
    chars[start..end].iter().collect()
}

fn candidate_key(c: &PullRequestReviewerCandidate) -> (PullRequestReviewerKind, String) {
    (c.kind, c.id.clone())
}

pub fn merge_reviewer_candidates(
    loaded: &[PullRequestReviewerCandidate],
    searched: &[PullRequestReviewerCandidate],
    query: &str,
) -> Vec<PullRequestReviewerCandidate> {
    let needle = js_trim(query).to_lowercase();
    let known: HashSet<(PullRequestReviewerKind, String)> =
        loaded.iter().map(candidate_key).collect();
    let host_matches: HashSet<(PullRequestReviewerKind, String)> =
        searched.iter().map(candidate_key).collect();
    let mut out = Vec::new();
    for cand in loaded {
        let key = candidate_key(cand);
        if host_matches.contains(&key)
            || needle.is_empty()
            || cand.login.to_lowercase().contains(&needle)
            || cand
                .name
                .as_deref()
                .unwrap_or("")
                .to_lowercase()
                .contains(&needle)
        {
            out.push(cand.clone());
        }
    }
    for cand in searched {
        let key = candidate_key(cand);
        if !known.contains(&key) {
            out.push(cand.clone());
        }
    }
    out
}

pub fn host_reviewer_query(input: &ReviewerSearchInput<'_>) -> Option<String> {
    let debounced = js_trim(input.debounced_query);
    if input.searchable && input.loaded.is_some_and(|l| l.truncated) && !debounced.is_empty() {
        Some(debounced)
    } else {
        None
    }
}

pub fn reviewer_candidate_view(
    input: &ReviewerSearchInput<'_>,
    search: &ReviewerSearchState<'_>,
) -> ReviewerCandidateView {
    let query = js_trim(input.query);
    let host_query = host_reviewer_query(input);
    let searched = host_query.as_deref() == Some(&query);

    let candidates = merge_reviewer_candidates(
        input.loaded.map(|l| l.candidates.as_slice()).unwrap_or(&[]),
        if searched {
            search.data.map(|d| d.candidates.as_slice()).unwrap_or(&[])
        } else {
            &[]
        },
        &query,
    );
    let searching =
        input.searchable && input.loaded.is_some_and(|l| l.truncated) && !query.is_empty();
    let search_error = if searched {
        search.error.map(|s| s.to_owned())
    } else {
        None
    };
    let truncation = if !input.loaded.is_some_and(|l| l.truncated) {
        None
    } else if !input.searchable {
        Some(ReviewerTruncation::Unsearchable)
    } else if query.is_empty() {
        Some(ReviewerTruncation::Searchable)
    } else if !searched {
        None
    } else if search_error.is_some() {
        Some(ReviewerTruncation::SearchFailed)
    } else if search.data.is_some_and(|d| d.truncated) {
        Some(ReviewerTruncation::SearchTruncated)
    } else {
        None
    };
    let search_pending = candidates.is_empty() && searching && (!searched || search.is_pending);
    ReviewerCandidateView {
        candidates,
        search_pending,
        search_error,
        truncation,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn reviewer(
        login: &str,
        name: Option<&str>,
        kind: Option<PullRequestReviewerKind>,
        is_requested: bool,
    ) -> PullRequestReviewerCandidate {
        PullRequestReviewerCandidate {
            is_bot: None,
            login: login.to_owned(),
            name: name.map(|s| s.to_owned()),
            avatar_url: None,
            id: login.to_owned(),
            kind: kind.unwrap_or(PullRequestReviewerKind::User),
            is_requested,
        }
    }

    fn r(login: &str) -> PullRequestReviewerCandidate {
        reviewer(login, None, None, false)
    }

    #[test]
    fn merge_cases() {
        // 1. narrows by login or name
        let loaded = vec![
            r("ada"),
            reviewer("grace", Some("Grace Hopper"), None, false),
            r("linus"),
        ];
        assert_eq!(
            merge_reviewer_candidates(&loaded, &[], "HOP")
                .iter()
                .map(|c| c.login.clone())
                .collect::<Vec<_>>(),
            vec!["grace"]
        );
        // 2. adds host-only after loaded
        let loaded = vec![r("ada"), r("adam")];
        let searched = vec![r("adam"), r("adalbert")];
        assert_eq!(
            merge_reviewer_candidates(&loaded, &searched, "ada")
                .iter()
                .map(|c| c.login.clone())
                .collect::<Vec<_>>(),
            vec!["ada", "adam", "adalbert"]
        );
        // 3. keeps loaded entry when both list same id
        let loaded = vec![reviewer("ada", None, None, true)];
        assert_eq!(
            merge_reviewer_candidates(&loaded, &[r("ada")], "ada"),
            loaded
        );
        // 4. host match on field absent from loaded
        let loaded = vec![reviewer("ada", None, None, true)];
        assert_eq!(
            merge_reviewer_candidates(&loaded, &[r("ada")], "ada@example.com"),
            loaded
        );
        // 5. tells team from person sharing id
        let loaded = vec![reviewer(
            "core",
            None,
            Some(PullRequestReviewerKind::Team),
            true,
        )];
        let res = merge_reviewer_candidates(&loaded, &[r("core")], "core");
        assert_eq!(
            res.iter().map(|c| c.kind).collect::<Vec<_>>(),
            vec![PullRequestReviewerKind::Team, PullRequestReviewerKind::User]
        );
    }

    #[test]
    fn view_table() {
        let ada = r("ada");
        let grace = r("grace");
        let first_page = PullRequestReviewerCandidateList {
            candidates: vec![ada.clone(), grace.clone()],
            truncated: true,
        };
        let zed = r("zed");
        let zelda = r("zelda");

        struct Row {
            searchable: bool,
            query: &'static str,
            debounced: &'static str,
            search_data: Option<PullRequestReviewerCandidateList>,
            is_pending: bool,
            error: Option<&'static str>,
            expected_host: Option<&'static str>,
            expected_logins: Vec<&'static str>,
            expected_pending: bool,
            expected_trunc: Option<ReviewerTruncation>,
        }
        let idle_data = None;
        let rows = vec![
            Row {
                searchable: false,
                query: "zed",
                debounced: "zed",
                search_data: idle_data.clone(),
                is_pending: false,
                error: None,
                expected_host: None,
                expected_logins: vec![],
                expected_pending: false,
                expected_trunc: Some(ReviewerTruncation::Unsearchable),
            },
            Row {
                searchable: true,
                query: "zed",
                debounced: "zed",
                search_data: Some(PullRequestReviewerCandidateList {
                    candidates: vec![zed.clone()],
                    truncated: false,
                }),
                is_pending: false,
                error: None,
                expected_host: Some("zed"),
                expected_logins: vec!["zed"],
                expected_pending: false,
                expected_trunc: None,
            },
            Row {
                searchable: true,
                query: "zed",
                debounced: "ze",
                search_data: Some(PullRequestReviewerCandidateList {
                    candidates: vec![zelda.clone()],
                    truncated: false,
                }),
                is_pending: false,
                error: None,
                expected_host: Some("ze"),
                expected_logins: vec![],
                expected_pending: true,
                expected_trunc: None,
            },
            Row {
                searchable: true,
                query: "gr",
                debounced: "gr",
                search_data: None,
                is_pending: false,
                error: Some("rate limited"),
                expected_host: Some("gr"),
                expected_logins: vec!["grace"],
                expected_pending: false,
                expected_trunc: Some(ReviewerTruncation::SearchFailed),
            },
            Row {
                searchable: true,
                query: "",
                debounced: "",
                search_data: None,
                is_pending: false,
                error: None,
                expected_host: None,
                expected_logins: vec!["ada", "grace"],
                expected_pending: false,
                expected_trunc: Some(ReviewerTruncation::Searchable),
            },
        ];
        for row in rows {
            let input = ReviewerSearchInput {
                loaded: Some(&first_page),
                searchable: row.searchable,
                query: row.query,
                debounced_query: row.debounced,
            };
            let search = ReviewerSearchState {
                data: row.search_data.as_ref(),
                is_pending: row.is_pending,
                error: row.error,
            };
            let host = host_reviewer_query(&input);
            assert_eq!(
                host.as_deref(),
                row.expected_host,
                "host query row searchable={} query={}",
                row.searchable,
                row.query
            );
            let view = reviewer_candidate_view(&input, &search);
            assert_eq!(
                view.candidates
                    .iter()
                    .map(|c| c.login.as_str())
                    .collect::<Vec<_>>(),
                row.expected_logins,
                "logins row query={}",
                row.query
            );
            assert_eq!(
                view.search_pending, row.expected_pending,
                "pending row query={}",
                row.query
            );
            assert_eq!(
                view.truncation, row.expected_trunc,
                "trunc row query={}",
                row.query
            );
        }
    }

    #[test]
    fn extra_cases() {
        let ada = r("Ada");
        let bob = reviewer("bob", Some("ÉMILE"), None, false);
        // 7
        let logins = merge_reviewer_candidates(&[ada.clone(), bob.clone()], &[], "  émile ")
            .iter()
            .map(|c| c.login.clone())
            .collect::<Vec<_>>();
        assert_eq!(logins, vec!["bob"]);
        let logins = merge_reviewer_candidates(&[ada.clone(), bob.clone()], &[], "  ")
            .iter()
            .map(|c| c.login.clone())
            .collect::<Vec<_>>();
        assert_eq!(logins, vec!["Ada", "bob"]);
        // 8
        let first_page_not_trunc = PullRequestReviewerCandidateList {
            candidates: vec![r("ada"), r("grace")],
            truncated: false,
        };
        let input = ReviewerSearchInput {
            loaded: Some(&first_page_not_trunc),
            searchable: true,
            query: "zz",
            debounced_query: "zz",
        };
        let search = ReviewerSearchState {
            data: None,
            is_pending: false,
            error: None,
        };
        let view = reviewer_candidate_view(&input, &search);
        assert!(view.candidates.is_empty());
        assert!(!view.search_pending);
        assert!(view.search_error.is_none());
        assert!(view.truncation.is_none());

        // 9 host_reviewer_query loaded None
        let input = ReviewerSearchInput {
            loaded: None,
            searchable: true,
            query: "a",
            debounced_query: "a",
        };
        assert_eq!(host_reviewer_query(&input), None);

        // 10 search truncated
        let first_page = PullRequestReviewerCandidateList {
            candidates: vec![r("ada")],
            truncated: true,
        };
        let input = ReviewerSearchInput {
            loaded: Some(&first_page),
            searchable: true,
            query: "zz",
            debounced_query: " zz ",
        };
        let search = ReviewerSearchState {
            data: Some(&PullRequestReviewerCandidateList {
                candidates: vec![],
                truncated: true,
            }),
            is_pending: false,
            error: None,
        };
        let view = reviewer_candidate_view(&input, &search);
        assert!(view.candidates.is_empty());
        assert!(!view.search_pending);
        assert!(view.search_error.is_none());
        assert_eq!(view.truncation, Some(ReviewerTruncation::SearchTruncated));

        // 11 pending true, searched false (debounced not yet)
        let input = ReviewerSearchInput {
            loaded: Some(&first_page),
            searchable: true,
            query: "zz",
            debounced_query: "zz",
        };
        let search = ReviewerSearchState {
            data: None,
            is_pending: true,
            error: None,
        };
        let view = reviewer_candidate_view(&input, &search);
        assert!(view.candidates.is_empty());
        assert!(view.search_pending);
        assert_eq!(view.truncation, None);
    }
}
