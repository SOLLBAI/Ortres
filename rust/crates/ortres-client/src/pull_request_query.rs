const MAX_QUALIFIER_VALUES: usize = 10;
const MAX_QUALIFIER_LENGTH: usize = 200;
const MAX_TEXT_LENGTH: usize = 200;

fn is_js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{FEFF}'
}

fn js_trim(s: &str) -> &str {
    let chars: Vec<char> = s.chars().collect();
    let mut si = 0;
    while si < chars.len() && is_js_space(chars[si]) {
        si += 1;
    }
    let mut ei = chars.len();
    while ei > si && is_js_space(chars[ei - 1]) {
        ei -= 1;
    }
    let mut byte_start = 0;
    let mut byte_end = s.len();
    for (i, (b, _)) in s.char_indices().enumerate() {
        if i == si {
            byte_start = b;
        }
        if i == ei {
            byte_end = b;
            break;
        }
    }
    if ei == chars.len() {
        byte_end = s.len();
    }
    if si == 0 && ei == chars.len() {
        s
    } else {
        &s[byte_start..byte_end]
    }
}

fn slice_utf16(s: &str, max: usize) -> &str {
    let mut units = 0usize;
    let mut end_byte = 0usize;
    for (b, ch) in s.char_indices() {
        let ulen = ch.len_utf16();
        if units + ulen > max {
            break;
        }
        units += ulen;
        end_byte = b + ch.len_utf8();
    }
    &s[..end_byte]
}

fn qualifier_value(raw: &str) -> String {
    let no_quotes = raw.replace('"', "");
    js_trim(&no_quotes).to_owned()
}

fn tokenize_correct(raw: &str) -> Vec<String> {
    let chars: Vec<char> = raw.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if is_js_space(chars[i]) {
            i += 1;
            continue;
        }
        let mut token = String::new();
        while i < chars.len() && !is_js_space(chars[i]) {
            if chars[i] == '"' {
                let mut j = i + 1;
                while j < chars.len() && chars[j] != '"' {
                    j += 1;
                }
                if j < chars.len() {
                    token.extend(chars[i..=j].iter());
                    i = j + 1;
                } else {
                    break;
                }
            } else {
                token.push(chars[i]);
                i += 1;
            }
        }
        if token.is_empty() {
            if i < chars.len() && chars[i] == '"' {
                i += 1;
            }
            continue;
        } else {
            tokens.push(token);
        }
    }
    tokens
}

fn split_qualifier_list(raw: &str) -> Vec<String> {
    let chars: Vec<char> = raw.chars().collect();
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ',' {
            let v = qualifier_value(&current);
            if !v.is_empty() {
                parts.push(v);
            }
            current.clear();
            i += 1;
        } else if chars[i] == '"' {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != '"' {
                j += 1;
            }
            if j < chars.len() {
                current.extend(chars[i..=j].iter());
                i = j + 1;
            } else if current.is_empty() {
                i += 1;
            } else {
                let v = qualifier_value(&current);
                if !v.is_empty() {
                    parts.push(v);
                }
                current.clear();
                i += 1;
            }
        } else {
            current.push(chars[i]);
            i += 1;
        }
    }
    if !current.is_empty() {
        let v = qualifier_value(&current);
        if !v.is_empty() {
            parts.push(v);
        }
    }
    parts
}

fn author_key(login: &str) -> String {
    let lower = login.to_lowercase();
    if lower == "@me" {
        "me".to_owned()
    } else {
        lower
    }
}

fn bounded_names(names: Vec<String>) -> Vec<String> {
    names
        .into_iter()
        .take(MAX_QUALIFIER_VALUES)
        .map(|name| {
            let sliced = slice_utf16(&name, MAX_QUALIFIER_LENGTH);
            js_trim(sliced).to_owned()
        })
        .filter(|name| !name.is_empty())
        .collect()
}

fn contains_line_break(s: &str) -> bool {
    s.chars()
        .any(|c| c == '\n' || c == '\r' || c == '\u{2028}' || c == '\u{2029}')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestDraftFilter {
    Only,
    Hide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestReviewFilter {
    Approved,
    ChangesRequested,
    ReviewRequired,
    NoReview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestChecksFilter {
    Passing,
    Failing,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PullRequestListFilters {
    pub draft: Option<PullRequestDraftFilter>,
    pub review: Option<PullRequestReviewFilter>,
    pub checks: Option<PullRequestChecksFilter>,
    pub labels: Option<Vec<Vec<String>>>,
    pub excluded_labels: Option<Vec<String>>,
    pub author: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedPullRequestQuery {
    pub text: String,
    pub filters: PullRequestListFilters,
}

fn parse_qualifier_token(token: &str) -> Option<(bool, String, String)> {
    if token.is_empty() {
        return None;
    }
    let (negated, rest_start) = if token.starts_with('-') {
        (true, 1)
    } else {
        (false, 0)
    };
    let rest = &token[rest_start..];
    let colon_idx = rest.find(':')?;
    if colon_idx == 0 {
        return None;
    }
    let key = &rest[..colon_idx];
    let group3 = &rest[colon_idx + 1..];
    if contains_line_break(group3) {
        return None;
    }
    let mut key_chars = key.chars();
    let first_k = key_chars.next()?;
    if !first_k.is_ascii_alphabetic() {
        return None;
    }
    if !key
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    Some((negated, key.to_owned(), group3.to_owned()))
}

pub fn parse_pull_request_query(raw: &str) -> ParsedPullRequestQuery {
    let tokens = tokenize_correct(raw);
    let mut text_tokens: Vec<String> = Vec::new();
    let mut labels: Vec<Vec<String>> = Vec::new();
    let mut excluded_labels: Vec<String> = Vec::new();
    let mut author: Option<Option<String>> = None;
    let mut draft: Option<PullRequestDraftFilter> = None;
    let mut review: Option<PullRequestReviewFilter> = None;
    let mut checks: Option<PullRequestChecksFilter> = None;

    for token in tokens {
        let qual = parse_qualifier_token(&token);
        let (negated, key, group3) = match qual {
            Some(v) => v,
            None => {
                text_tokens.push(token);
                continue;
            }
        };
        let value = qualifier_value(&group3);
        let switch_key = if value.is_empty() {
            String::new()
        } else {
            key.to_lowercase()
        };

        match switch_key.as_str() {
            "label" => {
                let names = bounded_names(split_qualifier_list(&group3));
                if names.is_empty() {
                    text_tokens.push(token);
                    continue;
                }
                if negated {
                    excluded_labels.extend(names);
                } else {
                    labels.push(names);
                }
            }
            "author" => {
                if negated {
                    text_tokens.push(token);
                    continue;
                }
                let login = {
                    let sliced = slice_utf16(&value, MAX_QUALIFIER_LENGTH);
                    js_trim(sliced).to_owned()
                };
                match &author {
                    None => author = Some(Some(login)),
                    Some(Some(existing)) => {
                        if author_key(existing) != author_key(&login) {
                            author = Some(None);
                        }
                    }
                    Some(None) => {}
                }
            }
            "draft" => {
                let lower = value.to_lowercase();
                if lower != "true" && lower != "false" {
                    text_tokens.push(token);
                    continue;
                }
                let is_true = lower == "true";
                let only = is_true != negated;
                draft = Some(if only {
                    PullRequestDraftFilter::Only
                } else {
                    PullRequestDraftFilter::Hide
                });
            }
            "review" => {
                if negated {
                    text_tokens.push(token);
                    continue;
                }
                let lower = value.to_lowercase();
                let mapped = match lower.as_str() {
                    "approved" => Some(PullRequestReviewFilter::Approved),
                    "changes_requested" | "changes-requested" => {
                        Some(PullRequestReviewFilter::ChangesRequested)
                    }
                    "required" | "review-required" => Some(PullRequestReviewFilter::ReviewRequired),
                    "none" => Some(PullRequestReviewFilter::NoReview),
                    _ => None,
                };
                if let Some(m) = mapped {
                    review = Some(m);
                } else {
                    text_tokens.push(token);
                }
            }
            "status" | "checks" => {
                if negated {
                    text_tokens.push(token);
                    continue;
                }
                let lower = value.to_lowercase();
                let mapped = match lower.as_str() {
                    "success" | "passing" => Some(PullRequestChecksFilter::Passing),
                    "failure" | "failing" => Some(PullRequestChecksFilter::Failing),
                    _ => None,
                };
                if let Some(m) = mapped {
                    checks = Some(m);
                } else {
                    text_tokens.push(token);
                }
            }
            "is" | "archived" | "state" | "repo" | "org" | "user" | "sort" => {}
            "" => {
                text_tokens.push(token);
            }
            _ => {
                if value.starts_with('/') {
                    text_tokens.push(token);
                    continue;
                }
                let parts = split_qualifier_list(&group3);
                let mapped: Vec<String> = parts
                    .into_iter()
                    .map(|name| {
                        if name.contains(':') {
                            name
                        } else {
                            format!("{}:{}", key, name)
                        }
                    })
                    .collect();
                let names = bounded_names(mapped);
                if names.is_empty() {
                    text_tokens.push(token);
                    continue;
                }
                if negated {
                    excluded_labels.extend(names);
                } else {
                    labels.push(names);
                }
            }
        }
    }

    let text_joined = text_tokens.join(" ");
    let text_sliced = slice_utf16(&text_joined, MAX_TEXT_LENGTH);
    let text_final = js_trim(text_sliced).to_owned();

    let mut filters = PullRequestListFilters::default();
    if !labels.is_empty() {
        filters.labels = Some(labels.into_iter().take(MAX_QUALIFIER_VALUES).collect());
    }
    if !excluded_labels.is_empty() {
        filters.excluded_labels = Some(
            excluded_labels
                .into_iter()
                .take(MAX_QUALIFIER_VALUES)
                .collect(),
        );
    }
    if let Some(Some(a)) = author {
        filters.author = Some(a);
    }
    filters.draft = draft;
    filters.review = review;
    filters.checks = checks;

    ParsedPullRequestQuery {
        text: text_final,
        filters,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestDraftFilterChange {
    pub query: String,
    pub filters: PullRequestListFilters,
}

pub fn apply_pull_request_draft_filter_change(
    query: &str,
    menu_filters: &PullRequestListFilters,
    next: &PullRequestListFilters,
) -> PullRequestDraftFilterChange {
    let typed = parse_pull_request_query(query).filters.draft;
    let menu_or_typed = typed.or(menu_filters.draft);
    if next.draft == menu_or_typed {
        let mut new_filters = next.clone();
        new_filters.draft = menu_filters.draft;
        return PullRequestDraftFilterChange {
            query: query.to_owned(),
            filters: new_filters,
        };
    }
    let new_query = if typed.is_none() {
        query.to_owned()
    } else {
        let tokens = tokenize_correct(query);
        let kept: Vec<String> = tokens
            .into_iter()
            .filter(|token| parse_pull_request_query(token).filters.draft.is_none())
            .collect();
        kept.join(" ")
    };
    PullRequestDraftFilterChange {
        query: new_query,
        filters: next.clone(),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn from_ts_cases() {
        let p = parse_pull_request_query(r#"label:"needs design" -label:wip Fix the parser"#);
        assert_eq!(p.text, "Fix the parser");
        assert_eq!(
            p.filters.labels,
            Some(vec![vec!["needs design".to_owned()]])
        );
        assert_eq!(p.filters.excluded_labels, Some(vec!["wip".to_owned()]));

        let p = parse_pull_request_query(r#"label:"needs design","wip""#);
        assert_eq!(
            p.filters.labels,
            Some(vec![vec!["needs design".to_owned(), "wip".to_owned()]])
        );
        let p = parse_pull_request_query("label:a,,b");
        assert_eq!(
            p.filters.labels,
            Some(vec![vec!["a".to_owned(), "b".to_owned()]])
        );

        let p = parse_pull_request_query("label:bug label:a,b");
        assert_eq!(
            p.filters.labels,
            Some(vec![
                vec!["bug".to_owned()],
                vec!["a".to_owned(), "b".to_owned()]
            ])
        );

        let p = parse_pull_request_query(
            "author:octocat DRAFT:false review:changes_requested status:failure",
        );
        assert_eq!(p.filters.author, Some("octocat".to_owned()));
        assert_eq!(p.filters.draft, Some(PullRequestDraftFilter::Hide));
        assert_eq!(
            p.filters.review,
            Some(PullRequestReviewFilter::ChangesRequested)
        );
        assert_eq!(p.filters.checks, Some(PullRequestChecksFilter::Failing));
        let p = parse_pull_request_query("-draft:true");
        assert_eq!(p.filters.draft, Some(PullRequestDraftFilter::Hide));

        let p = parse_pull_request_query("milestone:v2 draft:maybe status: parser");
        assert_eq!(
            p.filters.labels,
            Some(vec![vec!["milestone:v2".to_owned()]])
        );
        assert_eq!(p.text, "draft:maybe status: parser");
        let p = parse_pull_request_query("review:constructor checks:__proto__ Status:toString");
        assert_eq!(p.filters, PullRequestListFilters::default());
        assert_eq!(
            p.text,
            "review:constructor checks:__proto__ Status:toString"
        );

        let p = parse_pull_request_query(r#"label:"needs,triage""#);
        assert_eq!(
            p.filters.labels,
            Some(vec![vec!["needs,triage".to_owned()]])
        );
        let p = parse_pull_request_query(r#"label:"needs,triage",wip"#);
        assert_eq!(
            p.filters.labels,
            Some(vec![vec!["needs,triage".to_owned(), "wip".to_owned()]])
        );
        let p = parse_pull_request_query(r#"-label:"needs,triage""#);
        assert_eq!(
            p.filters.excluded_labels,
            Some(vec!["needs,triage".to_owned()])
        );

        let p = parse_pull_request_query(
            "is:pr state:open archived:false repo:org/repo org:org user:alice sort:updated-desc -repo:org/fork -state:closed fix",
        );
        assert_eq!(p.text, "fix");
        assert_eq!(p.filters, PullRequestListFilters::default());

        let p = parse_pull_request_query("author:alice author:bob");
        assert_eq!(p.filters.author, None);
        let p = parse_pull_request_query("author:me author:@me");
        assert_eq!(p.filters.author, Some("me".to_owned()));

        let many = (0..14)
            .map(|i| format!("l{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let long = "x".repeat(240);
        let query = format!(
            "label:{} label:{} author:{} {}",
            many,
            long,
            long,
            "fix ".repeat(80)
        );
        let p = parse_pull_request_query(&query);
        assert_eq!(p.filters.labels.as_ref().unwrap()[0].len(), 10);
        assert_eq!(p.filters.labels.as_ref().unwrap()[1], vec!["x".repeat(200)]);
        assert_eq!(p.filters.author, Some("x".repeat(200)));
        assert_eq!(p.text, "fix ".repeat(50).trim());

        let p = parse_pull_request_query("size:XXL");
        assert_eq!(p.filters.labels, Some(vec![vec!["size:XXL".to_owned()]]));
        assert_eq!(p.text, "");
        let p = parse_pull_request_query("vouch:trusted");
        assert_eq!(
            p.filters.labels,
            Some(vec![vec!["vouch:trusted".to_owned()]])
        );
        let p = parse_pull_request_query("size:S,XS");
        assert_eq!(
            p.filters.labels,
            Some(vec![vec!["size:S".to_owned(), "size:XS".to_owned()]])
        );
        let p = parse_pull_request_query("size:S,size:XS");
        assert_eq!(
            p.filters.labels,
            Some(vec![vec!["size:S".to_owned(), "size:XS".to_owned()]])
        );
        let p = parse_pull_request_query("-size:XXL");
        assert_eq!(p.filters.excluded_labels, Some(vec!["size:XXL".to_owned()]));
        let p = parse_pull_request_query("-size:S,XS");
        assert_eq!(
            p.filters.excluded_labels,
            Some(vec!["size:S".to_owned(), "size:XS".to_owned()])
        );

        let p = parse_pull_request_query("\"size:XXL\"");
        assert_eq!(p.filters.labels, None);
        assert_eq!(p.text, "\"size:XXL\"");
        let p = parse_pull_request_query("priority-1:high");
        assert_eq!(
            p.filters.labels,
            Some(vec![vec!["priority-1:high".to_owned()]])
        );
        assert_eq!(p.text, "");
        let p = parse_pull_request_query("https://github.com/pingdotgg/t3code/pull/1");
        assert_eq!(p.filters.labels, None);
        assert_eq!(p.text, "https://github.com/pingdotgg/t3code/pull/1");

        let p = parse_pull_request_query("area:web draft:true wizard label:bug");
        assert_eq!(
            p.filters.labels,
            Some(vec![vec!["area:web".to_owned()], vec!["bug".to_owned()]])
        );
        assert_eq!(p.filters.draft, Some(PullRequestDraftFilter::Only));
        assert_eq!(p.text, "wizard");

        let r = apply_pull_request_draft_filter_change(
            r#"draft:false fix label:"needs design""#,
            &PullRequestListFilters::default(),
            &PullRequestListFilters {
                draft: Some(PullRequestDraftFilter::Only),
                ..Default::default()
            },
        );
        assert_eq!(r.query, r#"fix label:"needs design""#);
        assert_eq!(r.filters.draft, Some(PullRequestDraftFilter::Only));

        let r = apply_pull_request_draft_filter_change(
            r#"draft:true "draft:false" fix"#,
            &PullRequestListFilters {
                draft: Some(PullRequestDraftFilter::Only),
                ..Default::default()
            },
            &PullRequestListFilters::default(),
        );
        assert_eq!(r.query, r#""draft:false" fix"#);
        assert_eq!(r.filters.draft, None);

        let r = apply_pull_request_draft_filter_change(
            "draft:false fix",
            &PullRequestListFilters {
                draft: Some(PullRequestDraftFilter::Only),
                ..Default::default()
            },
            &PullRequestListFilters {
                draft: Some(PullRequestDraftFilter::Hide),
                checks: Some(PullRequestChecksFilter::Passing),
                ..Default::default()
            },
        );
        assert_eq!(r.query, "draft:false fix");
        assert_eq!(r.filters.draft, Some(PullRequestDraftFilter::Only));
        assert_eq!(r.filters.checks, Some(PullRequestChecksFilter::Passing));
    }

    #[test]
    fn extra_table() {
        let cases: Vec<(&str, &str, PullRequestListFilters)> = vec![
            (
                "fix\u{a0}label:bug",
                "fix",
                PullRequestListFilters {
                    labels: Some(vec![vec!["bug".to_owned()]]),
                    ..Default::default()
                },
            ),
            (
                "label:\"a b",
                "label: a b",
                PullRequestListFilters::default(),
            ),
            (
                "-author:x fix",
                "-author:x fix",
                PullRequestListFilters::default(),
            ),
            (
                "label: fix",
                "label: fix",
                PullRequestListFilters::default(),
            ),
            (
                "\"quoted words\" label:x",
                "\"quoted words\"",
                PullRequestListFilters {
                    labels: Some(vec![vec!["x".to_owned()]]),
                    ..Default::default()
                },
            ),
            (
                "Author:Alice author:alice",
                "",
                PullRequestListFilters {
                    author: Some("Alice".to_owned()),
                    ..Default::default()
                },
            ),
            (
                "review:none checks:passing",
                "",
                PullRequestListFilters {
                    review: Some(PullRequestReviewFilter::NoReview),
                    checks: Some(PullRequestChecksFilter::Passing),
                    ..Default::default()
                },
            ),
            (
                "-review:approved",
                "-review:approved",
                PullRequestListFilters::default(),
            ),
            ("label:,,", "label:,,", PullRequestListFilters::default()),
            ("  a   b  ", "a b", PullRequestListFilters::default()),
            ("\u{feff}fix", "fix", PullRequestListFilters::default()),
            (
                "label:Ünïcode",
                "",
                PullRequestListFilters {
                    labels: Some(vec![vec!["Ünïcode".to_owned()]]),
                    ..Default::default()
                },
            ),
            ("-is:pr", "", PullRequestListFilters::default()),
            ("a:/b", "a:/b", PullRequestListFilters::default()),
            (
                "draft:TRUE -draft:false",
                "",
                PullRequestListFilters {
                    draft: Some(PullRequestDraftFilter::Only),
                    ..Default::default()
                },
            ),
        ];
        for (input, expected_text, expected_filters) in cases {
            let p = parse_pull_request_query(input);
            assert_eq!(p.text, expected_text, "input {:?}", input);
            assert_eq!(p.filters, expected_filters, "input {:?}", input);
        }
    }

    #[test]
    fn draft_menu_extra() {
        let r = apply_pull_request_draft_filter_change(
            "fix",
            &PullRequestListFilters {
                draft: Some(PullRequestDraftFilter::Hide),
                ..Default::default()
            },
            &PullRequestListFilters {
                draft: Some(PullRequestDraftFilter::Hide),
                review: Some(PullRequestReviewFilter::NoReview),
                ..Default::default()
            },
        );
        assert_eq!(r.query, "fix");
        assert_eq!(
            r.filters,
            PullRequestListFilters {
                draft: Some(PullRequestDraftFilter::Hide),
                review: Some(PullRequestReviewFilter::NoReview),
                ..Default::default()
            }
        );

        let r = apply_pull_request_draft_filter_change(
            "fix",
            &PullRequestListFilters::default(),
            &PullRequestListFilters {
                draft: Some(PullRequestDraftFilter::Only),
                ..Default::default()
            },
        );
        assert_eq!(r.query, "fix");
        assert_eq!(r.filters.draft, Some(PullRequestDraftFilter::Only));
    }
}
