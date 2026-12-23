use std::sync::atomic::{AtomicI64, Ordering};

use serde_json::{Value, json};

use super::super::server_origin_source_control_provider::tests::Origin;
use super::*;

fn provider(origin: &Arc<Origin>) -> (Arc<OriginPullRequestProvider>, Arc<AtomicI64>) {
    let clock = Arc::new(AtomicI64::new(0));
    let now = clock.clone();
    let now: Clock = Arc::new(move || now.load(Ordering::SeqCst));
    (make(origin.cli(Arc::new(|| 0)), now), clock)
}

fn repository() -> ProviderRepositoryRef {
    ProviderRepositoryRef {
        cwd: "/repo".to_owned(),
        repository: "acme/shop".to_owned(),
        host: "origin.cursor.com".to_owned(),
    }
}

/// Pull request 7 with this head, whose merge was prepared on base `b1`.
fn pull(head: &str) -> Value {
    json!({
        "number": "7", "title": "Fix", "webUrl": "https://cursor.com/x",
        "head": { "ref": "fix", "sha": head }, "base": { "ref": "main", "sha": "b1" },
        "version": {
            "headSha": head, "baseSha": "b1",
            "potentialMergeCommit": { "state": "prepared", "baseSha": "b1" },
        },
    })
}

fn decoded<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

fn failure(reason: OriginCliErrorReason) -> OriginCliError {
    OriginCliError {
        retry_at: Some(5.0),
        ..OriginCliError::new("read", "/repo", reason, "why")
    }
}

#[test]
fn offers_everything_the_host_can_do() {
    let offered = serde_json::to_value(capabilities()).unwrap();
    assert_eq!(
        offered,
        json!({
            "diff": true,
            "comment": true,
            "actions": ["merge", "ready", "draft", "close", "reopen"],
            "mergeMethods": ["merge", "squash"],
            "search": false,
            "reactions": false,
            "review": {
                "inlineComment": true,
                "reply": true,
                "resolve": true,
                "verdicts": ["comment", "approve", "request-changes"],
            },
            "reviewers": { "request": false, "listCandidates": false },
            "edit": { "changeRequest": true, "comment": true },
        })
    );
    assert_eq!(
        serde_json::to_value(viewer_permissions()).unwrap(),
        json!({
            "actions": offered["actions"],
            "comment": true,
            "resolve": true,
            "verdicts": offered["review"]["verdicts"],
            "requestReviewers": false,
        })
    );
}

#[test]
fn reports_failures_in_the_contracts_words() {
    let error = fail("getDiff", failure(OriginCliErrorReason::RateLimited));
    assert_eq!(error.provider, "cursor-origin");
    assert_eq!(error.operation, "getDiff");
    assert_eq!(error.reason, "rate-limited");
    assert_eq!(error.detail, "why");
    assert_eq!(error.retry_at, Some(5.0));
    let unreadable = fail("getDiff", failure(OriginCliErrorReason::InvalidResponse));
    assert_eq!(unreadable.reason, "failed");
    let error = unsupported("listLabels", "No labels.");
    assert_eq!((error.reason.as_str(), error.cause), ("failed", None));
}

#[test]
fn recovers_only_from_failures_worth_hiding() {
    use OriginCliErrorReason::{Failed, NotFound, RateLimited, Unauthenticated};
    let recovered = |reason, keep| recover(Err(failure(reason)), 1, keep).ok();
    assert_eq!(recovered(Failed, false), Some(1));
    assert_eq!(recovered(NotFound, false), Some(1));
    assert_eq!(recovered(NotFound, true), None);
    assert_eq!(recovered(RateLimited, false), None);
    assert_eq!(recovered(Unauthenticated, false), None);
    assert_eq!(recover(Ok(2), 1, false), Ok(2));
}

#[test]
fn turns_a_pull_request_into_a_row() {
    let mut value = pull("h1");
    value["draft"] = json!(true);
    value["updatedAt"] = json!(" 2026-01-02T00:00:00Z ");
    value["closedAt"] = json!(" ");
    value["additions"] = json!("3");
    value["author"] = json!({ "user": { "id": "u1", "handle": "ann" } });
    value["labels"] = json!([
        { "name": "bug", "color": "#ff0000", "description": "Broken" },
        { "name": "plain", "color": "#" },
    ]);
    let avatars = OriginAvatars::from([("u1".to_owned(), "https://a/1.png".to_owned())]);
    let row = to_provider_change_request(&decoded(value), Some(&avatars));
    assert_eq!(row.number, 7);
    assert_eq!(row.head_branch, "fix");
    assert_eq!(row.base_branch, "main");
    assert_eq!((row.state.as_str(), row.is_draft), ("open", true));
    assert_eq!(row.mergeability, "unknown");
    assert_eq!((row.additions, row.deletions), (3, 0));
    assert_eq!(row.created_at, "2026-01-02T00:00:00Z");
    assert_eq!(row.updated_at, "2026-01-02T00:00:00Z");
    assert_eq!((row.closed_at, row.merged_at), (None, None));
    let author = row.author.unwrap();
    assert_eq!(author.login, "ann");
    assert_eq!(author.avatar_url.as_deref(), Some("https://a/1.png"));
    let labels: Vec<_> = (row.labels.iter())
        .map(|label| (label.color.as_deref(), label.description.as_deref()))
        .collect();
    let expected = [(Some("ff0000"), Some("Broken")), (Some("888888"), None)];
    assert_eq!(labels, expected);
}

#[test]
fn groups_comments_into_threads() {
    let comment = |id: &str, updated: Value, thread: Value| {
        json!({
            "id": id, "body": id, "createdAt": "t0", "updatedAt": updated, "thread": thread,
        })
    };
    let first = json!({
        "id": "t1", "path": "a.rs", "side": "left", "startLine": "2", "endLine": 4,
        "version": { "headSha": "old" }, "resolvedAt": "t9",
    });
    let second = json!({ "id": "t2", "path": "b.rs", "startLine": 0 });
    let comments: Vec<OriginComment> = decoded(json!([
        comment("c1", json!("t0"), first.clone()),
        comment("general", Value::Null, Value::Null),
        comment("unplaced", Value::Null, json!({ "id": "t3", "path": "" })),
        comment("c2", Value::Null, second),
        comment("c3", json!("t5"), first),
    ]));
    let on_file: Vec<bool> = comments.iter().map(is_thread_comment).collect();
    assert_eq!(on_file, [true, false, false, true, true]);
    let threads = to_threads(&comments, &OriginAvatars::new(), Some("new"));
    let edits = |thread: &PullRequestReviewThread| -> Vec<(String, Option<String>)> {
        (thread.comments.iter())
            .map(|comment| (comment.id.clone(), comment.edited_at.clone()))
            .collect()
    };
    let [left, right] = threads.as_slice() else {
        panic!("expected two threads");
    };
    assert_eq!((left.id.as_str(), left.path.as_str()), ("t1", "a.rs"));
    assert_eq!((left.line, left.side.as_str()), (Some(4), "left"));
    assert!(left.is_resolved && left.is_outdated);
    assert_eq!(
        edits(left),
        [
            ("c1".to_owned(), None),
            ("c3".to_owned(), Some("t5".to_owned()))
        ]
    );
    assert_eq!((right.id.as_str(), right.path.as_str()), ("t2", "b.rs"));
    assert_eq!((right.line, right.side.as_str()), (None, "right"));
    assert!(!right.is_resolved && !right.is_outdated);
    assert_eq!(edits(right), [("c2".to_owned(), None)]);
    for head in [Some("old"), Some(""), None] {
        assert!(!to_threads(&comments, &OriginAvatars::new(), head)[0].is_outdated);
    }
}

#[test]
fn compares_what_dependent_reads_hang_off() {
    let seen: OriginPullRequest = decoded(pull("h1"));
    let mut renamed = pull("h1");
    renamed["title"] = json!("Other");
    assert!(same_basis(&seen, &decoded(renamed)));
    let merge = "/version/potentialMergeCommit";
    for (pointer, value) in [
        ("/head/sha".to_owned(), "h2"),
        ("/base/ref".to_owned(), "next"),
        ("/base/sha".to_owned(), "b2"),
        ("/version/headSha".to_owned(), "h2"),
        ("/version/baseSha".to_owned(), "b2"),
        (format!("{merge}/baseSha"), "b2"),
        (format!("{merge}/state"), "merge_conflict"),
    ] {
        let mut moved = pull("h1");
        *moved.pointer_mut(&pointer).unwrap() = json!(value);
        assert!(!same_basis(&seen, &decoded(moved)), "{pointer}");
    }
    for (field, value) in [("draft", json!(true)), ("state", json!("closed"))] {
        let mut moved = pull("h1");
        moved[field] = value;
        assert!(!same_basis(&seen, &decoded(moved)), "{field}");
    }
}

#[test]
fn names_a_version_by_its_commits() {
    let mut value = pull("h1");
    value["version"] = json!({ "headSha": "h0" });
    let key = version_key(&decoded(value.clone()));
    assert_eq!(key.as_deref(), Some("b1...h0"));
    value["base"] = json!({ "ref": "main" });
    assert_eq!(version_key(&decoded(value)), None);
}

#[tokio::test]
async fn keeps_repository_settings_for_five_minutes_once_read() {
    let settings = || (200, json!({ "name": "shop", "allowSquashMerge": false }));
    let origin = Origin::answering([(500, json!({})), settings(), settings(), (429, json!({}))]);
    let (provider, clock) = provider(&origin);
    let get = || provider.get_repository_settings("/repo", "acme/shop");
    assert_eq!(get().await, Ok(None));
    let read = get().await.unwrap().unwrap();
    assert_eq!(read.allow_squash_merge, Some(Some(false)));
    clock.store(5 * MINUTE_MS - 1, Ordering::SeqCst);
    get().await.unwrap();
    assert_eq!(origin.asked(), ["GET repos/acme/shop"; 2]);
    clock.store(5 * MINUTE_MS, Ordering::SeqCst);
    get().await.unwrap();
    clock.store(10 * MINUTE_MS, Ordering::SeqCst);
    let error = get().await.unwrap_err();
    assert_eq!(error.reason, OriginCliErrorReason::RateLimited);
}

#[tokio::test]
async fn shares_a_pull_request_for_a_second_until_it_is_forgotten() {
    let origin = Origin::answering(std::iter::repeat_n((200, pull("h1")), 3));
    let (provider, clock) = provider(&origin);
    provider.get_pull(&repository(), 7).await.unwrap();
    provider.get_pull(&repository(), 7).await.unwrap();
    assert_eq!(origin.asked(), ["GET repos/acme/shop/pulls/7"]);
    clock.store(SECOND_MS, Ordering::SeqCst);
    provider.get_pull(&repository(), 7).await.unwrap();
    assert_eq!(origin.asked().len(), 2);
    assert_eq!(provider.last_seen().len(), 1);
    provider.forget_pull(&repository(), 7);
    assert!(provider.last_seen().is_empty());
    provider.get_pull(&repository(), 7).await.unwrap();
    assert_eq!(origin.asked().len(), 3);
}

#[test]
fn remembers_the_most_recent_pull_requests() {
    let (provider, _) = provider(&Origin::answering([]));
    let seen: Arc<OriginPullRequest> = Arc::new(decoded(pull("h1")));
    for number in 0..MAX_LAST_SEEN {
        provider.remember(number.to_string(), seen.clone());
    }
    provider.remember("0".to_owned(), seen.clone());
    provider.remember("new".to_owned(), seen);
    let last_seen = provider.last_seen();
    assert_eq!(last_seen.len(), MAX_LAST_SEEN);
    assert_eq!(last_seen[0].0, "2");
    assert_eq!(last_seen[MAX_LAST_SEEN - 2].0, "0");
}

/// Runs `with_pull` on pull request 7, last seen at `h1`, with dependents that answer their head's
/// commit, or fail as told for `h1`. Returns the answer and the heads they were asked for.
async fn with_pull_seen(
    fresh: (u16, Value),
    guess: Option<OriginCliErrorReason>,
) -> (Read<String>, Vec<String>) {
    let origin = Origin::answering([fresh]);
    let (provider, _) = provider(&origin);
    let input = repository();
    provider.remember(pull_key(&input, 7), Arc::new(decoded(pull("h1"))));
    let asked = Mutex::new(Vec::new());
    let read = provider
        .with_pull(&input, 7, |pull_request| {
            let head = pull_request.head.sha.clone().unwrap();
            asked.lock().unwrap().push(head.clone());
            let failed = guess.filter(|_| head == "h1");
            async move { failed.map_or(Ok(head), |reason| Err(failure(reason))) }
        })
        .await;
    (read.map(|(_, head)| head), asked.into_inner().unwrap())
}

#[tokio::test]
async fn starts_dependent_reads_from_the_last_seen_version() {
    use OriginCliErrorReason::{Failed, NotFound, RateLimited};
    let fresh = |head: &str| (200, pull(head));
    let (read, asked) = with_pull_seen(fresh("h1"), None).await;
    assert_eq!(read.unwrap(), "h1");
    assert_eq!(asked, ["h1"]);

    // Moved since: the reads are redone, whether or not the guess failed.
    for guess in [None, Some(NotFound)] {
        let (read, asked) = with_pull_seen(fresh("h2"), guess).await;
        assert_eq!(read.unwrap(), "h2");
        assert_eq!(asked, ["h1", "h2"]);
    }

    for (head, guess) in [("h1", Failed), ("h2", RateLimited)] {
        let (read, asked) = with_pull_seen(fresh(head), Some(guess)).await;
        assert_eq!(read.unwrap_err().reason, guess);
        assert_eq!(asked, ["h1"]);
    }

    let (read, _) = with_pull_seen((404, json!({})), None).await;
    assert_eq!(read.unwrap_err().reason, NotFound);
}

#[tokio::test]
async fn reads_an_unseen_pull_request_before_its_dependents() {
    let origin = Origin::answering([(200, pull("h1"))]);
    let (provider, _) = provider(&origin);
    let (pull_request, number) = provider
        .with_pull(&repository(), 7, |pull_request| async move {
            Ok(pull_request.number)
        })
        .await
        .unwrap();
    assert_eq!((pull_request.number, number), (7, 7));
}

fn check_page(name: &str, next: Option<&str>) -> (u16, Value) {
    let run = json!({ "name": name, "status": "completed", "conclusion": "success" });
    (200, json!({ "checkRuns": [run], "nextPageToken": next }))
}

#[tokio::test]
async fn reads_every_page_of_checks() {
    let origin = Origin::answering([check_page("a", Some("p 2")), check_page("b", Some(""))]);
    let (provider, _) = provider(&origin);
    let input = repository();
    for _ in 0..2 {
        let read = provider.list_checks(&input, Some("h/1")).await.unwrap();
        let names: Vec<_> = read
            .checks
            .iter()
            .map(|check| check.name.as_str())
            .collect();
        assert_eq!(names, ["a", "b"]);
        assert!(!read.truncated);
    }
    let path = "GET repos/acme/shop/commits/h%2F1/check-runs?pageSize=100";
    let asked = [path.to_owned(), format!("{path}&pageToken=p+2")];
    assert_eq!(origin.asked(), asked);
    for sha in [None, Some("")] {
        let none = provider.list_checks(&input, sha).await.unwrap();
        assert_eq!(*none, OriginChecks::default());
    }
}

#[tokio::test]
async fn stops_a_paged_read_that_repeats_or_runs_too_long() {
    let repeating = vec![check_page("a", Some("p")), check_page("b", Some("p"))];
    let long = (0..MAX_PAGES).map(|page| check_page("a", Some(&page.to_string())));
    for (pages, read_pages) in [(repeating, 2), (long.collect(), MAX_PAGES)] {
        let (provider, _) = provider(&Origin::answering(pages));
        let read = provider.list_checks(&repository(), Some("h1")).await;
        let read = read.unwrap();
        assert_eq!((read.checks.len(), read.truncated), (read_pages, true));
    }
}

fn files(patch: Option<&str>) -> (u16, Value) {
    let file = json!({ "filename": "a.rs", "status": "modified", "patch": patch });
    (200, json!({ "files": [file] }))
}

#[tokio::test]
async fn keeps_a_patch_only_for_the_version_it_is_of() {
    let origin = Origin::answering([
        files(Some("@@ -1 +1 @@\n-a\n+b")),
        // Pushed to while the files were read.
        (200, pull("h2")),
        files(Some("@@ -1 +1 @@\n-a\n+b")),
        (200, pull("h1")),
    ]);
    let (provider, _) = provider(&origin);
    let input = repository();
    let get = || provider.pull_patch(&input, 7, "b1...h1");
    assert!(!get().await.unwrap().pinned);
    let patch = get().await.unwrap();
    assert!(patch.pinned && !patch.truncated);
    assert!(patch.patch.contains("+++ b/a.rs\n@@ -1 +1 @@\n-a\n+b\n"));
    get().await.unwrap();
    assert_eq!(
        origin.asked()[2..],
        [
            "GET repos/acme/shop/pulls/7/files?pageSize=100",
            "GET repos/acme/shop/pulls/7",
        ]
    );
}

#[tokio::test]
async fn reads_a_commits_patch_once() {
    let origin = Origin::answering([files(None)]);
    let (provider, _) = provider(&origin);
    for _ in 0..2 {
        let patch = provider.commit_patch(&repository(), "c1").await.unwrap();
        // Origin left out the hunks.
        assert!(patch.truncated && patch.pinned);
    }
    assert_eq!(
        origin.asked(),
        ["GET repos/acme/shop/commits/c1/files?pageSize=100"]
    );
}

async fn mergeability(
    pull_request: Value,
    responses: Vec<(u16, Value)>,
) -> (Read<Mergeability>, Vec<String>) {
    let origin = Origin::answering(responses);
    let (provider, _) = provider(&origin);
    let read = provider
        .mergeability_of(&repository(), 7, &decoded(pull_request))
        .await;
    assert!(origin.responses.lock().unwrap().is_empty());
    (read, origin.asked())
}

fn tip(sha: &str) -> (u16, Value) {
    (200, json!({ "object": { "sha": sha } }))
}

#[tokio::test]
async fn judges_a_merge_by_the_one_prepared_on_the_bases_tip() {
    let (read, asked) = mergeability(pull("h1"), vec![tip("b1")]).await;
    assert_eq!(read, Ok("mergeable"));
    assert_eq!(asked, ["GET repos/acme/shop/git/ref/heads%2Fmain"]);

    let mut closed = pull("h1");
    closed["state"] = json!("closed");
    let mut headless = pull("h1");
    headless["head"] = json!({ "ref": "fix" });
    for unjudged in [closed, headless] {
        assert_eq!(mergeability(unjudged, vec![]).await.0, Ok("unknown"));
    }
    for no_tip in [(500, json!({})), (200, json!({}))] {
        let (read, _) = mergeability(pull("h1"), vec![no_tip]).await;
        assert_eq!(read, Ok("unknown"));
    }
    let (read, _) = mergeability(pull("h1"), vec![(429, json!({}))]).await;
    assert_eq!(read.unwrap_err().reason, OriginCliErrorReason::RateLimited);
}

#[tokio::test]
async fn asks_origin_once_the_base_has_moved() {
    let conflict = json!([{ "kind": "checks" }, { "kind": "merge_conflict" }]);
    for (status, answer, expected) in [
        (
            200,
            json!({ "verdict": "mergeable", "headSha": "h1" }),
            "mergeable",
        ),
        (
            200,
            json!({ "verdict": "blocked", "blockers": conflict }),
            "conflicting",
        ),
        (200, json!({ "verdict": "blocked" }), "unknown"),
        (
            200,
            json!({ "verdict": "mergeable", "headSha": "h2" }),
            "unknown",
        ),
        (500, json!({}), "unknown"),
    ] {
        let responses = vec![tip("b2"), (status, answer)];
        let (read, asked) = mergeability(pull("h1"), responses).await;
        assert_eq!(read, Ok(expected));
        assert_eq!(
            asked[1],
            "GET repos/acme/shop/pulls/7/mergeability?expectedHeadSha=h1"
        );
    }
}

#[tokio::test]
async fn keeps_a_definite_mergeability() {
    let answer = |verdict: &str| (200, json!({ "verdict": verdict }));
    let origin = Origin::answering([tip("b2"), answer("blocked"), answer("mergeable"), tip("b2")]);
    let (provider, clock) = provider(&origin);
    let pull_request: OriginPullRequest = decoded(pull("h1"));
    let input = repository();
    let get = || provider.mergeability_of(&input, 7, &pull_request);
    assert_eq!(get().await, Ok("unknown"));
    assert_eq!(get().await, Ok("mergeable"));
    clock.store(2 * SECOND_MS, Ordering::SeqCst);
    assert_eq!(get().await, Ok("mergeable"));
    assert_eq!(origin.asked().len(), 4);
}
