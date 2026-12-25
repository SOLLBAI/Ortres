#![allow(dead_code)]
//! Port of `GitLabPullRequestCli.ts` lines 697–1004: review positions, list parameters and
//! reference searches.

use serde_json::{Map, Value, json};
use sha1_source::sha1;

use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::encode_uri_component;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::merge_messages_graphql_query::LIST_ITEM_GRAPHQL_FIELDS;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_decode_json_result::{
    js_trim, quote_git_patch_path,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_label::PullRequestReferenceCandidate;
use crate::git_index_stat as sha1_source;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestInvolvement, PullRequestListFilters, PullRequestReferenceSigil,
    PullRequestReviewCommentDraft, PullRequestReviewPosition,
};

pub type Params = Vec<(&'static str, String)>;

pub fn project_path(repository: &str) -> String {
    encode_uri_component(js_trim(repository))
}

/// `resolvePullRequestAuthorFilter` from the contracts, which `ortres-types` does not carry.
fn resolve_pull_request_author_filter(author: &str, viewer: &str) -> String {
    let trimmed = js_trim(author);
    let is_me = trimmed.eq_ignore_ascii_case("me") || trimmed.eq_ignore_ascii_case("@me");
    if !is_me || js_trim(viewer).is_empty() {
        trimmed.to_string()
    } else {
        viewer.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitLabReviewPositionLines {
    pub old_line: Option<i64>,
    pub new_line: Option<i64>,
}

pub fn git_lab_review_position_lines(
    position: &PullRequestReviewPosition,
) -> GitLabReviewPositionLines {
    let (old_line, new_line) = match position.kind.as_str() {
        "added" => (None, position.new_line),
        "deleted" => (position.old_line, None),
        _ => (position.old_line, position.new_line),
    };
    GitLabReviewPositionLines { old_line, new_line }
}

pub fn git_lab_diff_header(old_path: &str, new_path: &str) -> String {
    format!(
        "diff --git {} {}\n",
        quote_git_patch_path(&format!("a/{old_path}")),
        quote_git_patch_path(&format!("b/{new_path}"))
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitLabLineCounters {
    pub old: i64,
    pub new: i64,
}

/// `@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@` at the start of a line.
fn hunk(line: &str) -> Option<(i64, i64)> {
    fn number(value: &str) -> Option<(i64, &str)> {
        let digits = value.len() - value.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let (number, rest) = value.split_at(digits);
        Some((number.parse().ok()?, rest))
    }
    fn count(value: &str) -> &str {
        value
            .strip_prefix(',')
            .and_then(number)
            .map_or(value, |(_, rest)| rest)
    }
    let (old, rest) = number(line.strip_prefix("@@ -")?)?;
    let (new, rest) = number(count(rest).strip_prefix(" +")?)?;
    count(rest).starts_with(" @@").then_some((old, new))
}

pub fn git_lab_line_counters(
    patch: &str,
    header: &str,
    position: &PullRequestReviewPosition,
) -> Option<GitLabLineCounters> {
    if position.kind == "context" {
        return Some(GitLabLineCounters {
            old: position.old_line?,
            new: position.new_line?,
        });
    }
    let start = format!("\n{patch}").find(&format!("\n{header}"))?;
    let from = start + header.len().saturating_sub(1);
    let end = patch
        .get(from..)
        .and_then(|rest| rest.find("\ndiff --git "))
        .map_or(patch.len(), |at| from + at);
    let section = patch.get(start..end)?;
    let first_hunk = section.find("\n@@ ")?;
    let mut old_line = 0;
    let mut new_line = 0;
    for line in section.get(first_hunk + 1..)?.split('\n') {
        let here = GitLabLineCounters {
            old: old_line,
            new: new_line,
        };
        if let Some((old, new)) = hunk(line) {
            old_line = old;
            new_line = new;
        } else if line.starts_with('+') {
            if position.kind == "added" && Some(new_line) == position.new_line {
                return Some(here);
            }
            new_line += 1;
        } else if line.starts_with('-') {
            if position.kind == "deleted" && Some(old_line) == position.old_line {
                return Some(here);
            }
            old_line += 1;
        } else if line.starts_with(' ') {
            old_line += 1;
            new_line += 1;
        }
    }
    None
}

pub fn git_lab_line_range_end(
    file_hash: &str,
    position: &PullRequestReviewPosition,
    counters: Option<GitLabLineCounters>,
) -> Value {
    let lines = git_lab_review_position_lines(position);
    let old_line = counters.map_or_else(|| lines.old_line.unwrap_or(0), |at| at.old);
    let new_line = counters.map_or_else(|| lines.new_line.unwrap_or(0), |at| at.new);
    let kind = match position.kind.as_str() {
        "added" => Some("new"),
        "deleted" => Some("old"),
        _ => None,
    };
    let mut end = Map::new();
    end.insert(
        "line_code".to_string(),
        json!(format!("{file_hash}_{old_line}_{new_line}")),
    );
    end.insert("type".to_string(), json!(kind));
    if let Some(line) = lines.old_line {
        end.insert("old_line".to_string(), json!(line));
    }
    if let Some(line) = lines.new_line {
        end.insert("new_line".to_string(), json!(line));
    }
    Value::Object(end)
}

/// `gitLabLineRange`; `None` is the empty object the TypeScript spreads into the position.
pub fn git_lab_line_range(patch: &str, comment: &PullRequestReviewCommentDraft) -> Option<Value> {
    let start = comment.start_position.as_ref()?;
    let file_hash = hex::encode(sha1(comment.path.as_bytes()));
    let header = git_lab_diff_header(
        comment.old_path.as_deref().unwrap_or(&comment.path),
        &comment.path,
    );
    let first = git_lab_line_range_end(
        &file_hash,
        start,
        git_lab_line_counters(patch, &header, start),
    );
    let last = git_lab_line_range_end(
        &file_hash,
        &comment.position,
        git_lab_line_counters(patch, &header, &comment.position),
    );
    (first.get("line_code") != last.get("line_code"))
        .then(|| json!({ "start": first, "end": last }))
}

pub fn state_param(state: &str) -> &str {
    if state == "open" { "opened" } else { state }
}

pub fn involvement_params(involvement: PullRequestInvolvement, viewer: &str) -> Params {
    match involvement {
        PullRequestInvolvement::Authored => vec![("author_username", viewer.to_string())],
        PullRequestInvolvement::Reviewing => vec![("reviewer_username", viewer.to_string())],
        PullRequestInvolvement::All => Vec::new(),
    }
}

pub struct ListableLabels {
    pub required: Vec<String>,
    pub excluded: Vec<String>,
}

pub fn listable_labels(filters: &PullRequestListFilters) -> ListableLabels {
    fn listable<'a>(names: impl Iterator<Item = &'a String>) -> Vec<String> {
        names
            .filter(|name| {
                let trimmed = js_trim(name);
                !name.contains(',')
                    && !trimmed.eq_ignore_ascii_case("none")
                    && !trimmed.eq_ignore_ascii_case("any")
            })
            .cloned()
            .collect()
    }
    ListableLabels {
        required: listable(
            filters
                .labels
                .iter()
                .flatten()
                .filter(|group| group.len() == 1)
                .flatten(),
        ),
        excluded: listable(filters.excluded_labels.iter().flatten()),
    }
}

pub fn filter_params(
    filters: Option<&PullRequestListFilters>,
    involvement: PullRequestInvolvement,
    viewer: &str,
) -> Params {
    let Some(filters) = filters else {
        return Vec::new();
    };
    let ListableLabels { required, excluded } = listable_labels(filters);
    let mut params = Vec::new();
    if !required.is_empty() {
        params.push(("labels", required.join(",")));
    }
    if !excluded.is_empty() {
        params.push(("not[labels]", excluded.join(",")));
    }
    if let Some(author) = &filters.author
        && involvement != PullRequestInvolvement::Authored
    {
        params.push((
            "author_username",
            resolve_pull_request_author_filter(author, viewer),
        ));
    }
    if let Some(assignee) = &filters.assignee {
        params.push(("assignee_username", js_trim(assignee).to_string()));
    }
    if let Some(draft) = &filters.draft {
        let wip = if draft == "only" { "yes" } else { "no" };
        params.push(("wip", wip.to_string()));
    }
    match filters.review.as_deref() {
        Some("approved") => params.push(("approved_by_usernames[]", "Any".to_string())),
        Some("none") => params.push(("approved_by_ids[]", "None".to_string())),
        _ => {}
    }
    params
}

pub struct GraphqlListQueryInput<'a> {
    pub repository: &'a str,
    pub state: &'a str,
    pub involvement: PullRequestInvolvement,
    pub viewer: &'a str,
    pub query: Option<&'a str>,
    pub filters: Option<&'a PullRequestListFilters>,
    pub first: usize,
    pub after: Option<&'a str>,
}

pub struct GraphqlListQuery {
    pub query: String,
    pub variables: Map<String, Value>,
}

pub fn graphql_list_query(input: &GraphqlListQueryInput<'_>) -> GraphqlListQuery {
    let none = PullRequestListFilters::default();
    let filters = input.filters.unwrap_or(&none);
    let ListableLabels { required, excluded } = listable_labels(filters);
    let search = js_trim(input.query.unwrap_or_default());
    let author = if input.involvement == PullRequestInvolvement::Authored {
        Some(input.viewer.to_string())
    } else {
        filters
            .author
            .as_ref()
            .map(|author| resolve_pull_request_author_filter(author, input.viewer))
    };
    let mut args: Vec<(&str, &str, Value)> = vec![(
        "state",
        "MergeRequestState",
        json!(state_param(input.state)),
    )];
    if let Some(author) = author {
        args.push(("authorUsername", "String", json!(author)));
    }
    if let Some(assignee) = &filters.assignee {
        args.push(("assigneeUsername", "String", json!(js_trim(assignee))));
    }
    if input.involvement == PullRequestInvolvement::Reviewing {
        args.push(("reviewerUsername", "String", json!(input.viewer)));
    }
    if !search.is_empty() {
        args.push(("search", "String", json!(search)));
    }
    if !required.is_empty() {
        args.push(("labels", "[String!]", json!(required)));
    }
    if let Some(draft) = &filters.draft {
        args.push(("draft", "Boolean", json!(draft == "only")));
    }
    if filters.review.as_deref() == Some("approved") {
        args.push(("approvedBy", "[String!]", json!(["Any"])));
    }
    if filters.review.as_deref() == Some("changes-requested")
        && input.involvement != PullRequestInvolvement::Reviewing
    {
        args.push((
            "reviewStates",
            "[MergeRequestReviewState!]",
            json!(["REQUESTED_CHANGES"]),
        ));
    }
    let mut declarations = vec![
        "$fullPath: ID!".to_string(),
        "$first: Int!".to_string(),
        "$after: String".to_string(),
    ];
    let mut usages = vec![
        "sort: UPDATED_DESC".to_string(),
        "first: $first".to_string(),
        "after: $after".to_string(),
    ];
    for (name, kind, _) in &args {
        declarations.push(format!("${name}: {kind}"));
        usages.push(format!("{name}: ${name}"));
    }
    if !excluded.is_empty() {
        declarations.push("$notLabels: [String!]".to_string());
        usages.push("not: { labels: $notLabels }".to_string());
    }
    let query = format!(
        "query({}) {{
  metadata {{ enterprise }}
  project(fullPath: $fullPath) {{
    mergeRequests({}) {{
      pageInfo {{ hasNextPage endCursor }}
      nodes {{ {LIST_ITEM_GRAPHQL_FIELDS} }}
    }}
  }}
}}",
        declarations.join(", "),
        usages.join(", ")
    );
    let mut variables = Map::new();
    variables.insert("fullPath".to_string(), json!(js_trim(input.repository)));
    variables.insert("first".to_string(), json!(input.first));
    variables.insert("after".to_string(), json!(input.after));
    for (name, _, value) in args {
        variables.insert(name.to_string(), value);
    }
    if !excluded.is_empty() {
        variables.insert("notLabels".to_string(), json!(excluded));
    }
    GraphqlListQuery { query, variables }
}

/// `RESUME_AFTER_PATTERN`: `^[\w.:~+-]{1,128}$`.
pub fn is_resume_after(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:~+-".contains(&byte))
}

pub fn diff_cursor_page(cursor: &str) -> Option<i64> {
    let shaped = cursor.len() <= 7
        && !cursor.starts_with('0')
        && cursor.bytes().all(|byte| byte.is_ascii_digit());
    if shaped { cursor.parse().ok() } else { None }
}

pub fn search_params(search: Option<&str>) -> Params {
    let trimmed = js_trim(search.unwrap_or_default());
    if trimmed.is_empty() {
        Vec::new()
    } else {
        vec![("search", trimmed.to_string())]
    }
}

pub fn host_search_params(search: Option<&str>) -> Params {
    if js_trim(search.unwrap_or_default()).encode_utf16().count() >= 3 {
        search_params(search)
    } else {
        Vec::new()
    }
}

pub const REFERENCE_PAGE_SIZE: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceSearch {
    pub kind: &'static str,
    pub params: Params,
}

pub fn reference_searches(
    search: Option<&str>,
    sigil: Option<PullRequestReferenceSigil>,
) -> Vec<ReferenceSearch> {
    let text = js_trim(search.unwrap_or_default());
    let numeric = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let mut recent: Params = vec![
        ("order_by", "updated_at".to_string()),
        ("sort", "desc".to_string()),
    ];
    let searched = host_search_params(Some(text));
    if !numeric && !searched.is_empty() {
        recent.extend(searched);
        recent.push(("in", "title".to_string()));
    }
    let kinds: &[&'static str] = match sigil {
        Some(PullRequestReferenceSigil::Hash) => &["issue"],
        Some(PullRequestReferenceSigil::Bang) => &["change-request"],
        None => &["issue", "change-request"],
    };
    let exact = kinds
        .iter()
        .filter(|_| numeric)
        .map(|&kind| ReferenceSearch {
            kind,
            params: vec![("iids[]", text.to_string())],
        });
    exact
        .chain(kinds.iter().map(|&kind| ReferenceSearch {
            kind,
            params: recent.clone(),
        }))
        .collect()
}

pub struct ReferencePage {
    pub items: Vec<PullRequestReferenceCandidate>,
    pub raw_count: usize,
}

pub struct ReferenceCandidates {
    pub items: Vec<PullRequestReferenceCandidate>,
    pub truncated: bool,
}

pub fn merge_reference_pages(pages: Vec<ReferencePage>) -> ReferenceCandidates {
    let truncated = pages
        .iter()
        .any(|page| page.raw_count >= REFERENCE_PAGE_SIZE);
    ReferenceCandidates {
        items: pages.into_iter().flat_map(|page| page.items).collect(),
        truncated,
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn asks_for_a_numeric_references_iid_besides_the_recent_issues_and_merge_requests() {
        let recent: Params = vec![
            ("order_by", "updated_at".to_string()),
            ("sort", "desc".to_string()),
        ];
        let search = |kind, params: &Params| ReferenceSearch {
            kind,
            params: params.clone(),
        };
        let iid: Params = vec![("iids[]", "12".to_string())];
        assert_eq!(
            reference_searches(Some("12"), None),
            vec![
                search("issue", &iid),
                search("change-request", &iid),
                search("issue", &recent),
                search("change-request", &recent),
            ]
        );
        let mut titled = recent.clone();
        titled.push(("search", "crash".to_string()));
        titled.push(("in", "title".to_string()));
        assert_eq!(
            reference_searches(Some("crash"), None),
            vec![search("issue", &titled), search("change-request", &titled)]
        );
        assert_eq!(
            reference_searches(Some("cr"), None),
            vec![search("issue", &recent), search("change-request", &recent)]
        );
        assert_eq!(
            reference_searches(Some("12"), Some(PullRequestReferenceSigil::Bang)),
            vec![
                search("change-request", &iid),
                search("change-request", &recent)
            ]
        );
        assert_eq!(
            reference_searches(None, Some(PullRequestReferenceSigil::Hash)),
            vec![search("issue", &recent)]
        );
    }
}
