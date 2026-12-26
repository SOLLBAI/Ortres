//! Pull request watches and the wakes they queue, as `Orchestrator.ts` keeps them.

use ortres_store::thread_pull_requests::{
    ChangeRequestHosts, thread_pull_request_keys_equal, thread_pull_requests_of,
};
use ortres_store::thread_records::records::ThreadRecords;
use serde_json::{Value, json};

use super::values::{find, list, millis, spread, text};
use crate::pull_request_watch::tag_names::{
    NotificationOutcome, NotificationSource, OrchestrationV2Notification, PullRequestWatchWake,
    combine_pull_request_wakes,
};

/// `threadPullRequestLinksEqual`: two `linkedPullRequest` values, each `null` or a link.
pub fn thread_pull_request_links_equal(left: &Value, right: &Value) -> bool {
    left.is_null() == right.is_null()
        && ["projectId", "repository", "number", "url"]
            .iter()
            .all(|key| left[*key] == right[*key])
}

/// `withPullRequestWatch`: the link with `watch`, or with the watch it had marked as ended.
pub fn with_pull_request_watch(link: &Value, watch: Option<Value>) -> Value {
    let mut rest = link.clone();
    let Some(map) = rest.as_object_mut() else {
        return rest;
    };
    let previous = map.shift_remove("watch");
    let ended = map.shift_remove("endedWatch");
    let (key, value) = match watch {
        Some(watch) => ("watch", Some(watch)),
        None => ("endedWatch", previous.or(ended)),
    };
    if let Some(value) = value {
        map.insert(key.to_owned(), value);
    }
    rest
}

/// `withUntil`.
pub fn with_until(watch: &Value, until: Option<&str>) -> Value {
    let mut watch = watch.clone();
    let Some(until) = until else {
        return watch;
    };
    if until == text(&watch, "until").unwrap_or("checks") {
        return watch;
    }
    if let Some(map) = watch.as_object_mut() {
        if until == "merged" {
            map.insert("until".to_owned(), json!(until));
        } else {
            map.shift_remove("until");
        }
    }
    watch
}

/// `withoutChecksAnswer`.
pub fn without_checks_answer(watch: &Value) -> Value {
    let mut watch = watch.clone();
    if let Some(map) = watch.as_object_mut() {
        map.shift_remove("checksPending");
    }
    watch
}

/// `syncedPullRequestWatch`.
pub fn synced_pull_request_watch(existing: Option<&Value>, command: &Value) -> Option<Value> {
    if command["watch"].is_null() {
        return None;
    }
    // Only the agent sets `until`, so a read in flight keeps what the watch has now.
    let until = existing
        .and_then(|watch| text(watch, "until"))
        .unwrap_or("checks");
    let watch = with_until(&command["watch"], Some(until));
    // A push cleared the answer while this read was in flight, so its answer is the old head's.
    if command.get("checksPendingBefore").is_none()
        || existing.is_some_and(|watch| watch.get("checksPending").is_some())
    {
        return Some(watch);
    }
    Some(without_checks_answer(&watch))
}

/// `legacyPullRequestLink`. `canonical_url` is `canonicalizeGitCafePullRequestUrl`.
pub fn legacy_pull_request_link(
    hosts: &dyn ChangeRequestHosts,
    canonical_url: impl FnOnce(&str) -> String,
    thread: &Value,
    linked: &Value,
    now: &str,
) -> Value {
    // A thread with only the legacy field reads as one link under its legacy key.
    let key = thread_pull_requests_of(hosts, &json!({ "linkedPullRequest": linked }))
        .into_iter()
        .next()
        .unwrap_or_default();
    let existing = thread_pull_requests_of(hosts, thread)
        .into_iter()
        .find(|link| thread_pull_request_keys_equal(hosts, link, &key));
    let mut link = json!({
        "host": key["host"],
        "repository": key["repository"],
        "number": key["number"],
        "url": canonical_url(text(linked, "url").unwrap_or_default()),
        "source": "manual",
        "linkedAt": now,
        "snapshot": null,
        "stack": null,
    });
    let existing = existing.unwrap_or_default();
    for field in ["repositoryWebUrl", "endedWatch"] {
        if let Some(value) = existing.get(field) {
            link[field] = value.clone();
        }
    }
    with_pull_request_watch(&link, existing.get("watch").cloned())
}

/// `pullRequestSnapshotEndsWatch`.
pub fn pull_request_snapshot_ends_watch(snapshot: &Value, watch_started_at: &Value) -> bool {
    match text(snapshot, "state") {
        Some("merged") => true,
        // A restarted watch can see a closed snapshot from before the PR reopened.
        Some("closed") => {
            millis(snapshot, "syncedAt")
                >= watch_started_at
                    .as_str()
                    .and_then(ortres_shared::date_parse::date_parse)
                    .unwrap_or_default()
        }
        _ => false,
    }
}

/// `monitorPullRequestStamps`, of a message's `notification.source`.
pub fn monitor_pull_request_stamps(source: &Value) -> Vec<&Value> {
    if source["kind"] != "monitor" {
        return Vec::new();
    }
    let Some(first) = source.get("pullRequest") else {
        return Vec::new();
    };
    [first]
        .into_iter()
        .chain(list(source, "otherPullRequests"))
        .collect()
}

fn message_stamps(message: &Value) -> Vec<&Value> {
    monitor_pull_request_stamps(&message["notification"]["source"])
}

/// `isStalePullRequestWatchStamp`.
pub fn is_stale_pull_request_watch_stamp(
    hosts: &dyn ChangeRequestHosts,
    projection: &ThreadRecords,
    stamp: &Value,
) -> bool {
    let Some(link) = thread_pull_requests_of(hosts, &projection.thread)
        .into_iter()
        .find(|candidate| {
            text(candidate, "source") != Some("stack-dismissed")
                && thread_pull_request_keys_equal(hosts, candidate, stamp)
        })
    else {
        return true;
    };
    let started_at = stamp.get("watchStartedAt");
    let watch = link.get("watch");
    if stamp["watchEnded"] == true {
        // The final notice outlives its watch, but a replacement watch supersedes it.
        let latest = watch.or_else(|| link.get("endedWatch"));
        return latest.and_then(|watch| watch.get("startedAt")) != started_at;
    }
    let Some(watch) = watch else {
        // A watch the server ended with a final notice still owes the wakes it queued before it.
        let ended_with_notice = projection.messages.iter().any(|message| {
            message_stamps(message).iter().any(|ending| {
                ending["watchEnded"] == true
                    && ending.get("watchStartedAt") == started_at
                    && thread_pull_request_keys_equal(hosts, ending, stamp)
            })
        });
        return !ended_with_notice
            || link
                .get("endedWatch")
                .and_then(|watch| watch.get("startedAt"))
                != started_at
            || pull_request_snapshot_ends_watch(&link["snapshot"], &stamp["watchStartedAt"]);
    };
    watch.get("startedAt") != started_at
        || (!stamp["headSha"].is_null() && watch["headSha"] != stamp["headSha"])
        || pull_request_snapshot_ends_watch(&link["snapshot"], &watch["startedAt"])
}

/// `isStalePullRequestWatchWake`.
pub fn is_stale_pull_request_watch_wake(
    hosts: &dyn ChangeRequestHosts,
    projection: &ThreadRecords,
    run: &Value,
) -> bool {
    let stamps = find(&projection.messages, text(run, "userMessageId"))
        .map(message_stamps)
        .unwrap_or_default();
    !stamps.is_empty()
        && stamps
            .iter()
            .all(|stamp| is_stale_pull_request_watch_stamp(hosts, projection, stamp))
}

fn section_wake(section: &Value) -> PullRequestWatchWake {
    PullRequestWatchWake {
        text: text(section, "text").unwrap_or_default().to_owned(),
        notification: OrchestrationV2Notification {
            source: NotificationSource::Monitor,
            outcome: match text(section, "outcome") {
                Some("completed") => NotificationOutcome::Completed,
                Some("failed") => NotificationOutcome::Failed,
                _ => NotificationOutcome::Updated,
            },
            summary: text(section, "summary").unwrap_or_default().to_owned(),
        },
    }
}

/// `withoutSection`.
pub fn without_section(stamp: &Value) -> Value {
    let mut stamp = stamp.clone();
    if let Some(map) = stamp.as_object_mut() {
        map.shift_remove("section");
    }
    stamp
}

/// `currentPullRequestWatchWake`: a queued wake covering several pull requests, rebuilt from the
/// ones still current, or `None` when it needs no change.
pub fn current_pull_request_watch_wake(
    hosts: &dyn ChangeRequestHosts,
    projection: &ThreadRecords,
    run: &Value,
) -> Option<Value> {
    let message = find(&projection.messages, text(run, "userMessageId"))?;
    let stamps = message_stamps(message);
    if stamps.len() < 2 {
        return None;
    }
    let current: Vec<&Value> = stamps
        .iter()
        .copied()
        .filter(|stamp| !is_stale_pull_request_watch_stamp(hosts, projection, stamp))
        .collect();
    let (first, rest) = current.split_first()?;
    if rest.len() == stamps.len() - 1 {
        return None;
    }
    let wakes = current
        .iter()
        .map(|stamp| stamp.get("section").map(section_wake))
        .collect::<Option<Vec<_>>>()?;
    let wake = combine_pull_request_wakes(&wakes)?;
    // A single section is used unchanged, with outcomes `NotificationOutcome` does not have.
    let outcome = first["section"]["outcome"]
        .as_str()
        .filter(|_| rest.is_empty())
        .unwrap_or(wake.notification.outcome.as_str());
    let mut source = json!({ "kind": "monitor" });
    if rest.is_empty() {
        source["pullRequest"] = without_section(first);
    } else {
        source["pullRequest"] = (*first).clone();
        source["otherPullRequests"] = rest.iter().copied().cloned().collect();
    }
    Some(spread(
        message,
        json!({
            "text": wake.text,
            "notification": {
                "source": source,
                "outcome": outcome,
                "summary": wake.notification.summary,
            },
        }),
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use ortres_store::thread_pull_requests::ChangeRequestLink;

    use super::*;

    struct NoHosts;

    impl ChangeRequestHosts for NoHosts {
        fn parse_change_request_url(&self, _url: &str) -> Option<ChangeRequestLink> {
            None
        }

        fn canonical_repository_key(&self, key: &str) -> String {
            key.to_owned()
        }

        fn has_repository_key(&self, _key: &str) -> bool {
            false
        }
    }

    const STARTED: &str = "2026-10-06T14:00:00.000Z";

    fn link(number: i64, watch: Option<Value>, snapshot: Value) -> Value {
        let mut link = json!({ "host": "github.com", "repository": "o/r", "number": number,
            "url": format!("https://github.com/o/r/pull/{number}"), "source": "manual",
            "snapshot": snapshot });
        if let Some(watch) = watch {
            link["watch"] = watch;
        }
        link
    }

    fn stamp(number: i64) -> Value {
        json!({ "host": "github.com", "repository": "o/r", "number": number,
            "watchStartedAt": STARTED, "headSha": "a",
            "section": { "text": format!("news {number}"), "outcome": "completed",
                "summary": format!("#{number}") } })
    }

    fn woken(links: Vec<Value>) -> ThreadRecords {
        ThreadRecords {
            thread: json!({ "pullRequests": links }),
            messages: vec![json!({ "id": "m", "text": "both", "notification": {
                "source": { "kind": "monitor", "pullRequest": stamp(1),
                    "otherPullRequests": [stamp(2)] } } })],
            ..Default::default()
        }
    }

    #[test]
    fn a_wake_drops_the_pull_requests_no_longer_watched() {
        let watch = json!({ "startedAt": STARTED, "headSha": "a" });
        let run = json!({ "userMessageId": "m" });
        let open = |number| link(number, Some(watch.clone()), json!({ "state": "open" }));
        let both = woken(vec![open(1), open(2)]);
        assert_eq!(current_pull_request_watch_wake(&NoHosts, &both, &run), None);
        assert!(!is_stale_pull_request_watch_wake(&NoHosts, &both, &run));
        let merged = link(2, Some(watch.clone()), json!({ "state": "merged" }));
        let one = woken(vec![open(1), merged]);
        let wake = current_pull_request_watch_wake(&NoHosts, &one, &run).unwrap();
        assert_eq!(wake["text"], "news 1");
        assert_eq!(wake["notification"]["summary"], "#1");
        assert_eq!(wake["notification"]["outcome"], "completed");
        assert_eq!(
            wake["notification"]["source"],
            json!({ "kind": "monitor", "pullRequest": without_section(&stamp(1)) })
        );
        let none = woken(vec![]);
        assert!(is_stale_pull_request_watch_wake(&NoHosts, &none, &run));
    }

    #[test]
    fn a_wake_left_with_one_pull_request_keeps_its_section_outcome() {
        let watch = json!({ "startedAt": STARTED, "headSha": "a" });
        let run = json!({ "userMessageId": "m" });
        for outcome in ["cancelled", "unknown", "failed", "updated", "completed"] {
            let merged = link(2, Some(watch.clone()), json!({ "state": "merged" }));
            let mut one = woken(vec![
                link(1, Some(watch.clone()), json!({ "state": "open" })),
                merged,
            ]);
            one.messages[0]["notification"]["source"]["pullRequest"]["section"]["outcome"] =
                json!(outcome);
            let wake = current_pull_request_watch_wake(&NoHosts, &one, &run).unwrap();
            assert_eq!(wake["notification"]["outcome"], outcome);
        }
    }

    #[test]
    fn an_ended_watch_owes_its_wakes_only_after_a_final_notice() {
        let mut ended = link(1, None, json!({ "state": "open" }));
        ended["endedWatch"] = json!({ "startedAt": STARTED });
        let mut projection = woken(vec![ended]);
        assert!(is_stale_pull_request_watch_stamp(
            &NoHosts,
            &projection,
            &stamp(1)
        ));
        let mut notice = stamp(1);
        notice["watchEnded"] = json!(true);
        assert!(!is_stale_pull_request_watch_stamp(
            &NoHosts,
            &projection,
            &notice
        ));
        projection.messages.push(json!({ "notification": {
            "source": { "kind": "monitor", "pullRequest": notice } } }));
        assert!(!is_stale_pull_request_watch_stamp(
            &NoHosts,
            &projection,
            &stamp(1)
        ));
    }

    #[test]
    fn a_closed_snapshot_ends_only_a_watch_older_than_it() {
        let at = |synced: &str| json!({ "state": "closed", "syncedAt": synced });
        let started = json!(STARTED);
        assert!(pull_request_snapshot_ends_watch(&at(STARTED), &started));
        assert!(!pull_request_snapshot_ends_watch(
            &at("2026-10-06T13:00:00.000Z"),
            &started
        ));
    }

    #[test]
    fn a_read_in_flight_keeps_until_and_drops_a_cleared_answer() {
        let command = json!({ "watch": { "startedAt": STARTED, "checksPending": true },
            "checksPendingBefore": true });
        let existing = json!({ "until": "merged" });
        assert_eq!(
            synced_pull_request_watch(Some(&existing), &command),
            Some(json!({ "startedAt": STARTED, "until": "merged" }))
        );
        assert_eq!(
            synced_pull_request_watch(None, &json!({ "watch": null })),
            None
        );
    }

    #[test]
    fn a_legacy_link_keeps_the_watch_of_the_link_it_replaces() {
        let linked = json!({ "projectId": "p", "repository": "O/R", "number": 1,
            "url": "https://github.com/O/R/pull/1" });
        let mut stored = link(1, Some(json!({ "startedAt": STARTED })), Value::Null);
        stored["repositoryWebUrl"] = json!("https://github.com/o/r");
        let thread = json!({ "pullRequests": [stored] });
        let made = legacy_pull_request_link(&NoHosts, str::to_owned, &thread, &linked, "now");
        assert_eq!(
            made,
            json!({ "host": "github.com", "repository": "o/r", "number": 1,
                "url": "https://github.com/O/R/pull/1", "source": "manual", "linkedAt": "now",
                "snapshot": null, "stack": null,
                "repositoryWebUrl": "https://github.com/o/r",
                "watch": { "startedAt": STARTED } })
        );
        assert!(thread_pull_request_links_equal(&linked, &linked));
        assert!(!thread_pull_request_links_equal(&linked, &Value::Null));
    }
}
