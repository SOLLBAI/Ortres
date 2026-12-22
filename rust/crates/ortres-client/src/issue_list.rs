//! Issue list pages, continuations and tracker groups, ported from
//! `packages/client-runtime/src/issueList.ts` and the four pure helpers in
//! `packages/client-runtime/src/state/issues.ts`.

use std::cmp::Ordering;
use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::locale_compare::locale_compare;

/// TS `IssueListSort`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueListSort {
    Updated,
    Created,
}

/// One entry of `HeldIssuePage.moreErrors`.
#[derive(Debug, Clone, PartialEq)]
pub struct MoreErrors {
    pub asked: Vec<String>,
    pub errors: Vec<Value>,
}

/// TS `HeldIssuePage`.
#[derive(Debug, Clone, PartialEq)]
pub struct HeldIssuePage {
    pub answer: Value,
    pub entries: Vec<Value>,
    pub errors: Vec<Value>,
    pub more_errors: Vec<MoreErrors>,
    /// TS `nextCursors` (string values).
    pub next_cursors: Map<String, Value>,
    /// TS `moreFailure`.
    pub more_failure: Option<String>,
}

/// TS `IssueGroup`. `rows` are entries with an `"environmentId"` key set; `errors` are the
/// `IssueListProjectError` objects with an `"environmentId"` key set.
#[derive(Debug, Clone, PartialEq)]
pub struct IssueGroup {
    pub tracker: Value,
    pub rows: Vec<Value>,
    pub errors: Vec<Value>,
    pub more: Vec<String>,
}

/// `str_field`: string field or `""`.
fn str_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn array_field(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn map_field(value: &Value, key: &str) -> Map<String, Value> {
    value
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// JS truthiness for JSON values (`if (value)`).
fn js_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `Date.parse` for the `toISOString()` texts the server writes: `YYYY-MM-DDTHH:MM:SS`, an
/// optional `.` with 1-9 fraction digits (milliseconds are the first three, padded), then `Z`
/// or `±HH:MM`. Anything else is `None` (JS `NaN`).
pub(crate) fn parse_iso_millis(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let digits = |start: usize, length: usize| -> Option<i64> {
        let slice = bytes.get(start..start + length)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let mut number = 0i64;
        for byte in slice {
            number = number * 10 + i64::from(byte - b'0');
        }
        Some(number)
    };
    let year = digits(0, 4)?;
    let month = digits(5, 2)?;
    let day = digits(8, 2)?;
    let hour = digits(11, 2)?;
    let minute = digits(14, 2)?;
    let second = digits(17, 2)?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut index = 19usize;
    let mut millis = 0i64;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        let count = index - start;
        if count == 0 || count > 9 {
            return None;
        }
        for slot in 0..3 {
            let digit = if slot < count {
                i64::from(bytes[start + slot] - b'0')
            } else {
                0
            };
            millis = millis * 10 + digit;
        }
    }
    let zone = *bytes.get(index)?;
    let offset_seconds = match zone {
        b'Z' => {
            index += 1;
            0
        }
        b'+' | b'-' => {
            if bytes.len() != index + 6 || bytes.get(index + 3) != Some(&b':') {
                return None;
            }
            let sign = if zone == b'+' { 1 } else { -1 };
            let hours = digits(index + 1, 2)?;
            let minutes = digits(index + 4, 2)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            index += 6;
            sign * (hours * 3_600 + minutes * 60)
        }
        _ => return None,
    };
    if index != bytes.len() {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset_seconds;
    Some(seconds * 1_000 + millis)
}

fn sort_date(entry: &Value, sort: IssueListSort) -> Option<i64> {
    let field = match sort {
        IssueListSort::Created => "createdAt",
        IssueListSort::Updated => "updatedAt",
    };
    parse_iso_millis(str_field(entry, field))
}

/// Newest first; a `None` (JS `NaN`) on either side compares as `Equal`.
fn compare_dates_newest_first(left: Option<i64>, right: Option<i64>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => right.cmp(&left),
        _ => Ordering::Equal,
    }
}

/// TS `issueOrder(sort)(left, right)`.
pub fn issue_order(sort: IssueListSort, left: &Value, right: &Value) -> Ordering {
    compare_dates_newest_first(sort_date(left, sort), sort_date(right, sort))
}

/// `${tracker} ${host.toLowerCase()}` from an object with `tracker` and `host`.
pub fn issue_tracker_key(tracker: &Value) -> String {
    format!(
        "{} {}",
        str_field(tracker, "tracker"),
        str_field(tracker, "host").to_lowercase()
    )
}

/// `issueEntryKey`.
pub fn issue_entry_key(entry: &Value) -> String {
    format!(
        "{}\u{0}{}\u{0}{}\u{0}{}",
        str_field(entry, "projectId"),
        str_field(entry, "host").to_lowercase(),
        str_field(entry, "scope").to_lowercase(),
        str_field(entry, "key"),
    )
}

/// `issueListIdentityKey`.
pub fn issue_list_identity_key(entry: &Value) -> String {
    format!(
        "{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}",
        str_field(entry, "projectId"),
        str_field(entry, "tracker"),
        str_field(entry, "host").to_lowercase(),
        str_field(entry, "scope").to_lowercase(),
        str_field(entry, "key"),
    )
}

/// `mergeIssueListPage`.
pub fn merge_issue_list_page(held: &[Value], page: &[Value]) -> Vec<Value> {
    if held.is_empty() {
        return page.to_vec();
    }
    if page.is_empty() {
        return held.to_vec();
    }
    let mut by_key: Vec<(String, Value)> = Vec::new();
    for entry in held.iter().chain(page.iter()) {
        let key = issue_entry_key(entry);
        if let Some(existing) = by_key.iter_mut().find(|(known, _)| *known == key) {
            existing.1 = entry.clone();
        } else {
            by_key.push((key, entry.clone()));
        }
    }
    let mut merged: Vec<Value> = by_key.into_iter().map(|(_, entry)| entry).collect();
    merged.sort_by(|left, right| issue_order(IssueListSort::Updated, left, right));
    merged
}

/// `mergeIssueListDelta`.
pub fn merge_issue_list_delta(held: &[Value], delta: &Value, sort: IssueListSort) -> Vec<Value> {
    if js_truthy(delta.get("reset")) {
        return array_field(delta, "added");
    }
    let mut by_identity: Vec<(String, Value)> = held
        .iter()
        .map(|entry| (issue_list_identity_key(entry), entry.clone()))
        .collect();
    for identity in array_field(delta, "removed") {
        let key = issue_list_identity_key(&identity);
        by_identity.retain(|(known, _)| *known != key);
    }
    for entry in array_field(delta, "added")
        .into_iter()
        .chain(array_field(delta, "updated"))
    {
        let key = issue_list_identity_key(&entry);
        if let Some(existing) = by_identity.iter_mut().find(|(known, _)| *known == key) {
            existing.1 = entry;
        } else {
            by_identity.push((key, entry));
        }
    }
    let mut merged: Vec<Value> = by_identity.into_iter().map(|(_, entry)| entry).collect();
    merged.sort_by(|left, right| issue_order(sort, left, right));
    merged
}

/// `sameIssueAnswerContent`: drops `poll` and `delta` and compares like `JSON.stringify`
/// (key order matters).
fn same_issue_answer_content(left: &Value, right: &Value) -> bool {
    let stripped = |value: &Value| -> String {
        let mut content = value.clone();
        if let Value::Object(object) = &mut content {
            object.shift_remove("poll");
            object.shift_remove("delta");
        }
        serde_json::to_string(&content).unwrap_or_default()
    };
    stripped(left) == stripped(right)
}

fn page_from_answer(answer: &Value) -> HeldIssuePage {
    HeldIssuePage {
        answer: answer.clone(),
        entries: array_field(answer, "entries"),
        errors: array_field(answer, "errors"),
        more_errors: Vec::new(),
        next_cursors: map_field(answer, "nextCursors"),
        more_failure: None,
    }
}

/// `holdIssuePages`. `None` = TS returned the same `pages` map (nothing changed).
pub fn hold_issue_pages(
    answers: &[(String, Value)],
    pages: &[(String, HeldIssuePage)],
) -> Option<Vec<(String, HeldIssuePage)>> {
    let mut changed = false;
    let mut next: Vec<(String, HeldIssuePage)> = pages.to_vec();
    let mut seen: HashSet<String> = HashSet::new();
    for (environment_id, answer) in answers {
        seen.insert(environment_id.clone());
        let previous = pages
            .iter()
            .find(|(known, _)| known == environment_id)
            .map(|(_, page)| page);
        if let Some(previous) = previous
            && same_issue_answer_content(&previous.answer, answer)
        {
            continue;
        }
        changed = true;
        let page = page_from_answer(answer);
        if let Some(existing) = next.iter_mut().find(|(known, _)| known == environment_id) {
            existing.1 = page;
        } else {
            next.push((environment_id.clone(), page));
        }
    }
    for (environment_id, _) in pages {
        if seen.contains(environment_id) {
            continue;
        }
        changed = true;
        next.retain(|(known, _)| known != environment_id);
    }
    if changed { Some(next) } else { None }
}

/// `sameIssueListAnswers`.
pub fn same_issue_list_answers(left: &[(String, Value)], right: &[(String, Value)]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right.iter())
        .all(|((left_id, left_answer), (right_id, right_answer))| {
            left_id == right_id && same_issue_answer_content(left_answer, right_answer)
        })
}

/// `issueCursorsForHost`: the entries whose key starts with `host + " "`.
pub fn issue_cursors_for_host(cursors: &Map<String, Value>, host: &str) -> Map<String, Value> {
    let prefix = format!("{host} ");
    let mut filtered = Map::new();
    for (key, value) in cursors {
        if key.starts_with(&prefix) {
            filtered.insert(key.clone(), value.clone());
        }
    }
    filtered
}

/// `continueIssuePage`. `next`: `Ok(answer)` or `Err(failure)` (TS `{ failure }`).
/// `asked: None` = TS default `page.nextCursors`.
pub fn continue_issue_page(
    page: &HeldIssuePage,
    next: Result<&Value, &str>,
    asked: Option<&Map<String, Value>>,
) -> HeldIssuePage {
    let next = match next {
        Ok(answer) => answer,
        Err(failure) => {
            let mut failed = page.clone();
            failed.more_failure = Some(failure.to_string());
            return failed;
        }
    };
    let asked: &Map<String, Value> = asked.unwrap_or(&page.next_cursors);
    let mut more_errors: Vec<MoreErrors> = page
        .more_errors
        .iter()
        .filter(|more| !more.asked.iter().any(|key| asked.contains_key(key)))
        .cloned()
        .collect();
    let next_errors = array_field(next, "errors");
    if !next_errors.is_empty() {
        more_errors.push(MoreErrors {
            asked: asked.keys().cloned().collect(),
            errors: next_errors,
        });
    }
    let mut errors = array_field(&page.answer, "errors");
    for more in &more_errors {
        errors.extend(more.errors.iter().cloned());
    }
    let mut next_cursors = Map::new();
    for (key, value) in &page.next_cursors {
        if !asked.contains_key(key) {
            next_cursors.insert(key.clone(), value.clone());
        }
    }
    for (key, value) in map_field(next, "nextCursors") {
        next_cursors.insert(key, value);
    }
    HeldIssuePage {
        answer: page.answer.clone(),
        entries: merge_issue_list_page(&page.entries, &array_field(next, "entries")),
        errors,
        more_errors,
        next_cursors,
        more_failure: None,
    }
}

fn group_index(groups: &[(String, IssueGroup)], key: &str) -> Option<usize> {
    groups.iter().position(|(known, _)| known == key)
}

/// TS `groupIssues`. `error_tracker_key(environment_id, project_id)` replaces the lookup of the
/// project's repository and `sourceControlClients.changeRequestHost`: it returns
/// `"<kind> <host lowercased>"` for the project's change request host, or `None`.
pub fn group_issues(
    held: &[(String, HeldIssuePage)],
    query: &str,
    error_tracker_key: impl Fn(&str, &str) -> Option<String>,
    sort: IssueListSort,
) -> Vec<IssueGroup> {
    let mut by_tracker: Vec<(String, IssueGroup)> = Vec::new();
    let mut listed: HashSet<String> = HashSet::new();
    let needle = query.to_lowercase();
    for (environment_id, page) in held {
        for tracker in array_field(&page.answer, "trackers") {
            let key = issue_tracker_key(&tracker);
            let index = match group_index(&by_tracker, &key) {
                Some(index) => index,
                None => {
                    by_tracker.push((
                        key.clone(),
                        IssueGroup {
                            tracker: tracker.clone(),
                            rows: Vec::new(),
                            errors: Vec::new(),
                            more: Vec::new(),
                        },
                    ));
                    by_tracker.len() - 1
                }
            };
            let group = &mut by_tracker[index].1;
            if !js_truthy(group.tracker.get("configured")) && js_truthy(tracker.get("configured")) {
                group.tracker = tracker.clone();
            }
            let host_prefix = format!("{} ", str_field(&tracker, "host"));
            if page
                .next_cursors
                .keys()
                .any(|cursor| cursor.starts_with(&host_prefix))
            {
                group.more.push(environment_id.clone());
            }
        }
        for entry in &page.entries {
            let key = issue_tracker_key(entry);
            let Some(index) = group_index(&by_tracker, &key) else {
                continue;
            };
            let group = &mut by_tracker[index].1;
            // A tracker that cannot search is narrowed here instead.
            let can_search = group
                .tracker
                .get("capabilities")
                .and_then(|capabilities| capabilities.get("search"))
                == Some(&Value::Bool(true));
            if !needle.is_empty()
                && !can_search
                && !str_field(entry, "title").to_lowercase().contains(&needle)
                && !str_field(entry, "displayKey")
                    .to_lowercase()
                    .contains(&needle)
            {
                continue;
            }
            let url = str_field(entry, "url").to_string();
            // Environments holding the same repository answer the same issue; the first one keeps it.
            if listed.contains(&url) {
                continue;
            }
            listed.insert(url);
            let mut row = entry.clone();
            if let Value::Object(object) = &mut row {
                object.insert(
                    "environmentId".to_string(),
                    Value::String(environment_id.clone()),
                );
            }
            group.rows.push(row);
        }
        for error in &page.errors {
            let project_id = str_field(error, "projectId");
            let index = error_tracker_key(environment_id, project_id)
                .and_then(|key| group_index(&by_tracker, &key))
                .or(if by_tracker.is_empty() { None } else { Some(0) });
            let Some(index) = index else {
                continue;
            };
            let mut row = error.clone();
            if let Value::Object(object) = &mut row {
                object.insert(
                    "environmentId".to_string(),
                    Value::String(environment_id.clone()),
                );
            }
            by_tracker[index].1.errors.push(row);
        }
    }
    for (_, group) in &mut by_tracker {
        group
            .rows
            .sort_by(|left, right| issue_order(sort, left, right));
    }
    let mut groups: Vec<IssueGroup> = by_tracker.into_iter().map(|(_, group)| group).collect();
    groups.sort_by(|left, right| {
        locale_compare(
            &issue_tracker_key(&left.tracker),
            &issue_tracker_key(&right.tracker),
        )
    });
    groups
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::{Map, Value, json};

    use super::{
        HeldIssuePage, IssueGroup, IssueListSort, continue_issue_page, group_issues,
        hold_issue_pages, issue_cursors_for_host, issue_list_identity_key, issue_tracker_key,
        merge_issue_list_delta, parse_iso_millis, same_issue_list_answers,
    };

    fn merge(mut base: Value, overrides: Value) -> Value {
        if let (Value::Object(base), Value::Object(extra)) = (&mut base, overrides) {
            for (name, value) in extra {
                base.insert(name, value);
            }
        }
        base
    }

    fn entry(key: &str, overrides: Value) -> Value {
        merge(
            json!({
                "tracker": "github",
                "host": "github.com",
                "scope": "acme/api",
                "displayKey": format!("#{key}"),
                "title": format!("Issue {key}"),
                "url": format!("https://github.com/acme/api/issues/{key}"),
                "author": null,
                "state": {"category": "open", "name": "open"},
                "createdAt": "2026-10-01T00:00:00.000Z",
                "updatedAt": "2026-10-01T00:00:00.000Z",
                "closedAt": null,
                "assignees": [],
                "labels": [],
                "commentCount": 0,
                "projectId": "api",
                "projectTitle": "api",
                "key": key,
            }),
            overrides,
        )
    }

    fn answer(overrides: Value) -> Value {
        merge(
            json!({
                "viewers": {},
                "trackers": [],
                "entries": [],
                "errors": [],
                "nextCursors": {},
            }),
            overrides,
        )
    }

    fn hold(a: &Value) -> HeldIssuePage {
        hold_issue_pages(&[("env-1".to_string(), a.clone())], &[])
            .expect("changed")
            .into_iter()
            .next()
            .expect("env-1")
            .1
    }

    fn cursor_map(pairs: &[(&str, &str)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), Value::String(value.to_string())))
            .collect()
    }

    fn cursor_pairs(map: &Map<String, Value>) -> BTreeMap<String, String> {
        map.iter()
            .map(|(key, value)| (key.clone(), value.as_str().unwrap_or("").to_string()))
            .collect()
    }

    fn keys(page: &HeldIssuePage) -> Vec<String> {
        page.entries
            .iter()
            .map(|entry| entry["key"].as_str().unwrap_or("").to_string())
            .collect()
    }

    fn error_messages(errors: &[Value]) -> Vec<String> {
        errors
            .iter()
            .map(|error| error["message"].as_str().unwrap_or("").to_string())
            .collect()
    }

    fn github() -> Value {
        json!({"tracker": "github", "host": "github.com", "projectCount": 1,
            "capabilities": {"labels": true, "assignees": true}, "configured": true, "detail": null})
    }

    fn linear() -> Value {
        json!({"tracker": "linear", "host": "linear.app", "projectCount": 1,
            "capabilities": {"labels": true, "assignees": true}, "configured": true, "detail": null})
    }

    fn linear_row(key: &str) -> Value {
        entry(
            key,
            json!({
                "tracker": "linear",
                "host": "linear.app",
                "scope": "ENG",
                "url": format!("https://linear.app/acme/issue/{key}"),
            }),
        )
    }

    fn more_for(page: &HeldIssuePage) -> Vec<(String, usize)> {
        group_issues(
            &[("env-1".to_string(), page.clone())],
            "",
            |_, _| None,
            IssueListSort::Updated,
        )
        .iter()
        .map(|group| {
            (
                group.tracker["host"].as_str().unwrap_or("").to_string(),
                group.more.len(),
            )
        })
        .collect()
    }

    #[test]
    fn continuation_errors_accumulate_and_a_retry_clears_them() {
        let failure = json!({"projectId": "api", "projectTitle": "api", "message": "rate limited"});
        let first_page_failure =
            json!({"projectId": "web", "projectTitle": "web", "message": "boom"});
        let cursors = cursor_map(&[("github.com acme/api", "c1"), ("linear.app ENG", "l1")]);
        let first = hold(&answer(json!({
            "errors": [first_page_failure],
            "nextCursors": cursors.clone(),
        })));
        let failed = continue_issue_page(
            &first,
            Ok(&answer(
                json!({"errors": [failure], "nextCursors": cursors.clone()}),
            )),
            Some(&cursors),
        );
        assert_eq!(error_messages(&failed.errors), ["boom", "rate limited"]);
        let retried = continue_issue_page(
            &failed,
            Ok(&answer(json!({"entries": [entry("2", json!({}))]}))),
            Some(&cursors),
        );
        assert_eq!(error_messages(&retried.errors), ["boom"]);
    }

    #[test]
    fn per_host_cursors_move_independently() {
        let failure = json!({"projectId": "api", "projectTitle": "api", "message": "rate limited"});
        let cursors = cursor_map(&[("github.com acme/api", "c1"), ("linear.app ENG", "l1")]);
        let first = hold(&answer(json!({"nextCursors": cursors.clone()})));
        let linear = issue_cursors_for_host(&cursors, "linear.app");
        assert_eq!(
            cursor_pairs(&linear),
            BTreeMap::from([("linear.app ENG".to_string(), "l1".to_string())])
        );
        let lf = continue_issue_page(
            &first,
            Ok(&answer(
                json!({"errors": [failure], "nextCursors": linear.clone()}),
            )),
            Some(&linear),
        );
        let next = continue_issue_page(
            &lf,
            Ok(&answer(json!({
                "entries": [entry("2", json!({}))],
                "nextCursors": {"github.com acme/api": "c2"},
            }))),
            Some(&issue_cursors_for_host(&lf.next_cursors, "github.com")),
        );
        assert_eq!(
            cursor_pairs(&next.next_cursors),
            BTreeMap::from([
                ("github.com acme/api".to_string(), "c2".to_string()),
                ("linear.app ENG".to_string(), "l1".to_string()),
            ])
        );
        assert_eq!(error_messages(&next.errors), ["rate limited"]);
        let done = continue_issue_page(
            &next,
            Ok(&answer(json!({}))),
            Some(&issue_cursors_for_host(&next.next_cursors, "github.com")),
        );
        assert_eq!(
            cursor_pairs(&done.next_cursors),
            BTreeMap::from([("linear.app ENG".to_string(), "l1".to_string())])
        );
    }

    #[test]
    fn environments_with_the_same_repository_list_an_issue_once() {
        let page = answer(json!({
            "trackers": [github()],
            "entries": [entry("1", json!({})), entry("2", json!({}))],
        }));
        let other = answer(json!({
            "trackers": [github()],
            "entries": [
                entry("1", json!({"projectId": "other"})),
                entry("2", json!({"projectId": "other"})),
            ],
        }));
        let held = hold_issue_pages(
            &[("env-1".to_string(), page), ("env-2".to_string(), other)],
            &[],
        )
        .expect("changed");
        let groups = group_issues(&held, "", |_, _| None, IssueListSort::Updated);
        assert_eq!(groups.len(), 1);
        let display_keys: Vec<&str> = groups[0]
            .rows
            .iter()
            .map(|row| row["displayKey"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(display_keys, ["#1", "#2"]);
    }

    #[test]
    fn two_linear_workspaces_keep_both_rows() {
        let row = |workspace: &str| {
            entry(
                "ENG-1",
                json!({
                    "tracker": "linear",
                    "host": "linear.app",
                    "scope": "ENG",
                    "url": format!("https://linear.app/{workspace}/issue/ENG-1"),
                }),
            )
        };
        let page_one = answer(json!({
            "trackers": [linear()],
            "entries": [row("acme")],
        }));
        let page_two = answer(json!({
            "trackers": [linear()],
            "entries": [row("globex")],
        }));
        let held = hold_issue_pages(
            &[
                ("env-1".to_string(), page_one),
                ("env-2".to_string(), page_two),
            ],
            &[],
        )
        .expect("changed");
        let groups = group_issues(&held, "", |_, _| None, IssueListSort::Updated);
        let urls: Vec<&str> = groups[0]
            .rows
            .iter()
            .map(|row| row["url"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(
            urls,
            [
                "https://linear.app/acme/issue/ENG-1",
                "https://linear.app/globex/issue/ENG-1"
            ]
        );
    }

    #[test]
    fn delta_applies_reset_removed_added_and_updated() {
        let e1 = entry("1", json!({}));
        let e2 = entry("2", json!({}));
        let e3 = entry("3", json!({}));
        let updated_e2 = entry(
            "2",
            json!({"title": "Updated", "updatedAt": "2026-10-03T00:00:00.000Z"}),
        );
        let identity = json!({
            "projectId": "api",
            "tracker": "github",
            "host": "github.com",
            "scope": "acme/api",
            "key": "1",
        });
        assert_eq!(
            issue_list_identity_key(&e1),
            issue_list_identity_key(&identity)
        );
        let merged = merge_issue_list_delta(
            &[e1.clone(), e2.clone()],
            &json!({
                "version": 2,
                "reset": false,
                "added": [e3.clone()],
                "updated": [updated_e2.clone()],
                "removed": [identity],
            }),
            IssueListSort::Updated,
        );
        let merged_keys: Vec<&str> = merged
            .iter()
            .map(|entry| entry["key"].as_str().unwrap_or(""))
            .collect();
        assert!(!merged_keys.contains(&"1"));
        assert!(merged_keys.contains(&"3"));
        let row_two = merged
            .iter()
            .find(|entry| entry["key"] == "2")
            .expect("updated row");
        assert_eq!(row_two["title"], "Updated");
        assert_eq!(
            merge_issue_list_delta(
                &[e1.clone(), e2.clone()],
                &json!({
                    "version": 3,
                    "reset": false,
                    "added": [],
                    "updated": [],
                    "removed": [],
                }),
                IssueListSort::Updated,
            ),
            [e1, e2]
        );
    }

    #[test]
    fn answers_compare_by_content_without_poll_bookkeeping() {
        let listed = answer(json!({"entries": [entry("1", json!({}))]}));
        assert!(same_issue_list_answers(
            &[("env-1".to_string(), listed.clone())],
            &[("env-1".to_string(), listed.clone())]
        ));
        let changed = answer(json!({"entries": [entry("1", json!({"title": "Changed"}))]}));
        assert!(!same_issue_list_answers(
            &[("env-1".to_string(), listed)],
            &[("env-1".to_string(), changed)]
        ));
    }

    #[test]
    fn poll_metadata_does_not_reset_continued_pages() {
        let first = answer(json!({
            "entries": [entry("1", json!({}))],
            "nextCursors": {"github.com acme/api": "c1"},
            "poll": {"version": 1, "notModified": false, "intervalMs": 45000},
        }));
        let continued = continue_issue_page(
            &hold(&first),
            Ok(&answer(json!({"entries": [entry("2", json!({}))]}))),
            Some(&cursor_map(&[("github.com acme/api", "c1")])),
        );
        assert_eq!(keys(&continued), ["1", "2"]);
        let idle = answer(json!({
            "entries": [entry("1", json!({}))],
            "nextCursors": {"github.com acme/api": "c1"},
            "poll": {"version": 1, "notModified": true, "intervalMs": 45000},
            "delta": {"version": 1, "reset": false, "added": [], "updated": [], "removed": []},
        }));
        assert!(same_issue_list_answers(
            &[("env-1".to_string(), first)],
            &[("env-1".to_string(), idle.clone())]
        ));
        assert_eq!(
            hold_issue_pages(
                &[("env-1".to_string(), idle)],
                &[("env-1".to_string(), continued.clone())]
            ),
            None
        );
        assert_eq!(keys(&continued), ["1", "2"]);
    }

    #[test]
    fn load_more_completeness_follows_the_next_cursors() {
        let first = hold(&answer(json!({
            "trackers": [github()],
            "entries": [entry("1", json!({}))],
            "nextCursors": {"github.com acme/api": "c1"},
        })));
        let second = continue_issue_page(
            &first,
            Ok(&answer(json!({
                "trackers": [github()],
                "entries": [entry("2", json!({}))],
                "nextCursors": {"github.com acme/api": "c2"},
            }))),
            Some(&cursor_map(&[("github.com acme/api", "c1")])),
        );
        assert_eq!(keys(&second), ["1", "2"]);
        assert_eq!(more_for(&second), [("github.com".to_string(), 1)]);
        let third = continue_issue_page(
            &second,
            Ok(&answer(json!({
                "trackers": [github()],
                "entries": [entry("3", json!({}))],
                "nextCursors": {},
            }))),
            Some(&cursor_map(&[("github.com acme/api", "c2")])),
        );
        assert_eq!(keys(&third), ["1", "2", "3"]);
        assert!(third.next_cursors.is_empty());
        assert_eq!(more_for(&third), [("github.com".to_string(), 0)]);

        let first = hold(&answer(json!({
            "trackers": [github(), linear()],
            "entries": [entry("1", json!({})), linear_row("ENG-1")],
            "nextCursors": {
                "github.com acme/api": "c1",
                "linear.app ENG": "l1",
            },
        })));
        assert_eq!(
            more_for(&first),
            [("github.com".to_string(), 1), ("linear.app".to_string(), 1)]
        );
        let github_done = continue_issue_page(
            &first,
            Ok(&answer(json!({
                "trackers": [github(), linear()],
                "entries": [entry("2", json!({}))],
                "nextCursors": {},
            }))),
            Some(&cursor_map(&[("github.com acme/api", "c1")])),
        );
        assert_eq!(keys(&github_done), ["1", "ENG-1", "2"]);
        assert_eq!(
            cursor_pairs(&github_done.next_cursors),
            BTreeMap::from([("linear.app ENG".to_string(), "l1".to_string())])
        );
        assert_eq!(
            more_for(&github_done),
            [("github.com".to_string(), 0), ("linear.app".to_string(), 1)]
        );

        let loaded = continue_issue_page(
            &hold(&answer(json!({
                "trackers": [github()],
                "entries": [entry("1", json!({}))],
                "nextCursors": {"github.com acme/api": "c1"},
            }))),
            Ok(&answer(json!({
                "trackers": [github()],
                "entries": [entry("2", json!({}))],
            }))),
            Some(&cursor_map(&[("github.com acme/api", "c1")])),
        );
        let other = answer(json!({
            "trackers": [github()],
            "entries": [entry("9", json!({"projectId": "web"}))],
            "nextCursors": {"github.com acme/web": "w1"},
        }));
        let replaced = hold_issue_pages(
            &[("env-1".to_string(), other)],
            &[("env-1".to_string(), loaded)],
        )
        .expect("changed");
        assert_eq!(keys(&replaced[0].1), ["9"]);
        assert_eq!(
            cursor_pairs(&replaced[0].1.next_cursors),
            BTreeMap::from([("github.com acme/web".to_string(), "w1".to_string())])
        );
    }

    type GroupSummary = (String, Vec<String>, Vec<String>, Vec<String>);

    fn group_row(tracker: &str, rows: &[&str], errors: &[&str], more: &[&str]) -> GroupSummary {
        (
            tracker.to_string(),
            rows.iter().map(|row| row.to_string()).collect(),
            errors.iter().map(|error| error.to_string()).collect(),
            more.iter().map(|item| item.to_string()).collect(),
        )
    }

    fn summarize(groups: &[IssueGroup]) -> Vec<GroupSummary> {
        groups
            .iter()
            .map(|group| {
                (
                    format!(
                        "{} {} {}",
                        group.tracker["tracker"].as_str().unwrap_or(""),
                        group.tracker["host"].as_str().unwrap_or(""),
                        group.tracker["configured"].as_bool().unwrap_or(false)
                    ),
                    group
                        .rows
                        .iter()
                        .map(|row| {
                            format!(
                                "{}@{}",
                                row["key"].as_str().unwrap_or(""),
                                row["environmentId"].as_str().unwrap_or("")
                            )
                        })
                        .collect(),
                    group
                        .errors
                        .iter()
                        .map(|error| {
                            format!(
                                "{}@{}",
                                error["message"].as_str().unwrap_or(""),
                                error["environmentId"].as_str().unwrap_or("")
                            )
                        })
                        .collect(),
                    group.more.clone(),
                )
            })
            .collect()
    }

    fn grouped_page() -> Vec<(String, HeldIssuePage)> {
        let gh = json!({"tracker": "github", "host": "GitHub.com", "projectCount": 1,
            "capabilities": {"labels": true, "assignees": true}, "configured": false, "detail": null});
        let gh2 = github();
        let lin = json!({"tracker": "linear", "host": "linear.app", "projectCount": 1,
            "capabilities": {"search": true}, "configured": true, "detail": null});
        let page = answer(json!({
            "trackers": [gh, lin],
            "entries": [
                entry("1", json!({"createdAt": "2026-09-05T00:00:00.000Z"})),
                entry("2", json!({"title": "Fix Login", "updatedAt": "2026-10-03T00:00:00Z", "createdAt": "2026-09-01T00:00:00.000Z"})),
                entry("3", json!({"updatedAt": "not a date"})),
                entry("ENG-1", json!({"tracker": "linear", "host": "linear.app", "scope": "ENG", "title": "zzz", "url": "https://linear.app/a/issue/ENG-1"})),
                entry("9", json!({"tracker": "jira", "host": "x"})),
            ],
            "errors": [
                {"projectId": "api", "projectTitle": "api", "message": "boom"},
                {"projectId": "web", "projectTitle": "web", "message": "nope"},
            ],
            "nextCursors": {"GitHub.com acme/api": "c", "linear.app ENG": "l"},
        }));
        let page2 = answer(json!({"trackers": [gh2]}));
        hold_issue_pages(&[("e1".to_string(), page), ("e2".to_string(), page2)], &[])
            .expect("changed")
    }

    #[test]
    fn groups_rows_errors_and_more_per_tracker() {
        let held = grouped_page();
        let groups = group_issues(&held, "", |_, _| None, IssueListSort::Updated);
        assert_eq!(
            summarize(&groups),
            vec![
                group_row(
                    "github github.com true",
                    &["2@e1", "1@e1", "3@e1"],
                    &["boom@e1", "nope@e1"],
                    &["e1"]
                ),
                group_row("linear linear.app true", &["ENG-1@e1"], &[], &["e1"]),
            ]
        );
    }

    #[test]
    fn searching_narrows_trackers_that_cannot_search() {
        let held = grouped_page();
        let groups = group_issues(&held, "LOGIN", |_, _| None, IssueListSort::Updated);
        assert_eq!(
            summarize(&groups),
            vec![
                group_row(
                    "github github.com true",
                    &["2@e1"],
                    &["boom@e1", "nope@e1"],
                    &["e1"]
                ),
                group_row("linear linear.app true", &["ENG-1@e1"], &[], &["e1"]),
            ]
        );
    }

    #[test]
    fn searching_by_display_key_with_created_sort() {
        let held = grouped_page();
        let groups = group_issues(&held, "#1", |_, _| None, IssueListSort::Created);
        assert_eq!(
            summarize(&groups),
            vec![
                group_row(
                    "github github.com true",
                    &["1@e1"],
                    &["boom@e1", "nope@e1"],
                    &["e1"]
                ),
                group_row("linear linear.app true", &["ENG-1@e1"], &[], &["e1"]),
            ]
        );
    }

    #[test]
    fn created_sort_uses_created_at() {
        let held = grouped_page();
        let groups = group_issues(&held, "", |_, _| None, IssueListSort::Created);
        assert_eq!(
            summarize(&groups),
            vec![
                group_row(
                    "github github.com true",
                    &["3@e1", "1@e1", "2@e1"],
                    &["boom@e1", "nope@e1"],
                    &["e1"]
                ),
                group_row("linear linear.app true", &["ENG-1@e1"], &[], &["e1"]),
            ]
        );
    }

    #[test]
    fn tracker_keys_and_host_cursors() {
        assert_eq!(
            issue_tracker_key(&json!({"tracker": "github", "host": "GitHub.COM"})),
            "github github.com"
        );
        let cursors = cursor_map(&[
            ("github.com a", "1"),
            ("github.comx b", "2"),
            ("GitHub.com c", "3"),
        ]);
        assert_eq!(
            cursor_pairs(&issue_cursors_for_host(&cursors, "github.com")),
            BTreeMap::from([("github.com a".to_string(), "1".to_string())])
        );
    }

    #[test]
    fn hold_pages_ignores_poll_flips_and_empty_answers_clear_pages() {
        let gh = json!({"tracker": "github", "host": "GitHub.com", "projectCount": 1,
            "capabilities": {"labels": true, "assignees": true}, "configured": false, "detail": null});
        let page = answer(json!({"trackers": [gh], "entries": [entry("1", json!({}))]}));
        let held = hold_issue_pages(&[("e1".to_string(), page.clone())], &[]).expect("changed");
        let with_poll = merge(page.clone(), json!({"poll": {"version": 2}}));
        assert_eq!(
            hold_issue_pages(&[("e1".to_string(), with_poll)], &held),
            None
        );
        assert_eq!(
            hold_issue_pages(&[], &held),
            Some(Vec::<(String, HeldIssuePage)>::new())
        );
        let with_viewers = merge(page, json!({"viewers": {"a": "b"}}));
        assert!(hold_issue_pages(&[("e1".to_string(), with_viewers)], &held).is_some());
    }

    #[test]
    fn a_failed_continuation_keeps_the_page_and_records_the_failure() {
        let gh = json!({"tracker": "github", "host": "GitHub.com", "projectCount": 1,
            "capabilities": {"labels": true, "assignees": true}, "configured": false, "detail": null});
        let page = answer(json!({"trackers": [gh], "entries": [entry("1", json!({}))]}));
        let held = hold_issue_pages(&[("e1".to_string(), page)], &[]).expect("changed");
        let failed = continue_issue_page(&held[0].1, Err("net down"), None);
        let mut expected = held[0].1.clone();
        expected.more_failure = Some("net down".to_string());
        assert_eq!(failed, expected);
    }

    #[test]
    fn parse_iso_millis_cases() {
        assert_eq!(
            parse_iso_millis("2026-10-01T00:00:00.000Z"),
            Some(1_790_812_800_000)
        );
        assert_eq!(
            parse_iso_millis("2026-10-03T00:00:00Z"),
            Some(1_790_985_600_000)
        );
        assert_eq!(
            parse_iso_millis("2026-10-01T02:00:00+02:00"),
            Some(1_790_812_800_000)
        );
        assert_eq!(parse_iso_millis("not a date"), None);
    }
}
