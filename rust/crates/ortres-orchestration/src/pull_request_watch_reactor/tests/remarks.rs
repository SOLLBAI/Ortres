//! Remarks, with the pages of review threads that the activity leaves out.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::fixture::*;
use crate::orchestrator::helpers::spread;

fn remark(id: &str, body: &str, created_at: &str) -> Value {
    json!({
        "id": id,
        "kind": "review-comment",
        "author": { "login": "reviewer", "name": null, "avatarUrl": null },
        "body": body,
        "createdAt": created_at,
        "url": null,
        "path": "src/index.ts",
        "reviewState": null,
    })
}

/// "wakes a watched thread once: %s".
#[tokio::test]
async fn wakes_a_watched_thread_once() {
    for mode in [
        "single page",
        "paginated",
        "page failure",
        "repeated cursor",
        "missing comments",
        "thread list truncated",
        "hidden reply",
    ] {
        let (world, host) = (watching(&[7]).await, Host::new());
        let initial = watch_of(&world, THREAD).await;
        let latest = "2999-01-01T00:00:03.000Z";
        let review = remark("review-1", "One more thing.", latest);
        let first_ten: Vec<Value> = (0..10)
            .map(|index| {
                let id = format!("old-{index}");
                remark(&id, "One more thing.", "1900-01-01T00:00:00.000Z")
            })
            .collect();
        let is_single = mode == "single page";
        let is_hidden = mode == "hidden reply";
        let is_incomplete = !is_single && !is_hidden && mode != "paginated";
        let recovering = Arc::new(AtomicBool::new(false));
        let pages = Arc::new(AtomicUsize::new(0));

        let has_recovered = Arc::clone(&recovering);
        host.answer_activity(move |_| {
            if is_single {
                return Ok(activity(std::slice::from_ref(&review)));
            }
            let mut comments = first_ten.clone();
            comments.push(spread(&review, json!({ "kind": "issue-comment" })));
            let is_cut = mode == "thread list truncated" && !has_recovered.load(Ordering::SeqCst);
            Ok(json!({
                "comments": comments,
                "commentCount": 13,
                "commentsTruncated": true,
                "reviewThreadsTruncated": is_cut,
                "reviewThreads": [{
                    "id": "review-thread",
                    "path": "src/index.ts",
                    "line": 1,
                    "side": "right",
                    "isResolved": false,
                    "isOutdated": false,
                    "comments": first_ten,
                    "commentCount": if is_hidden { 13 } else { 12 },
                    "nextCommentsCursor": "after-10",
                }],
                "commits": [],
            }))
        });
        let (has_recovered, count) = (Arc::clone(&recovering), Arc::clone(&pages));
        host.answer_thread_comments(move |input| {
            count.fetch_add(1, Ordering::SeqCst);
            assert_eq!(input["threadId"], "review-thread");
            let eleventh = remark("reply-11", "Eleventh reply.", "2999-01-01T00:00:01.000Z");
            let twelfth = remark("reply-12", "Twelfth reply.", "2999-01-01T00:00:02.000Z");
            if input["cursor"] == "after-10" {
                return Ok(json!({ "comments": [eleventh], "nextCursor": "after-11" }));
            }
            assert_eq!(input["cursor"], "after-11");
            let failing = if has_recovered.load(Ordering::SeqCst) {
                ""
            } else {
                mode
            };
            match failing {
                "page failure" => Err(json!({
                    "_tag": "PullRequestOperationError",
                    "operation": "threadComments",
                    "message": "Page unavailable",
                })),
                "repeated cursor" => {
                    Ok(json!({ "comments": [eleventh], "nextCursor": "after-11" }))
                }
                "missing comments" => Ok(json!({ "comments": [], "nextCursor": null })),
                _ => {
                    let page = json!({ "comments": [eleventh, twelfth], "nextCursor": null });
                    let hidden = if is_hidden {
                        json!({ "hiddenCount": 1 })
                    } else {
                        json!({})
                    };
                    Ok(spread(&page, hidden))
                }
            }
        });

        let reactor = reactor(&world, &host);
        if is_incomplete {
            sweep(&world, &reactor).await;
            let held = watch_of(&world, THREAD).await;
            assert_eq!(held["remarksThrough"], initial["remarksThrough"], "{mode}");
            assert_eq!(held["remarkIds"], initial["remarkIds"], "{mode}");
            assert_eq!(held["failedChecks"], json!(["lint"]), "{mode}");
            assert_eq!(summaries(&world).await, [""; 0], "{mode}");
            world.advance(1);
            recovering.store(true, Ordering::SeqCst);
        }
        sweep(&world, &reactor).await;
        let read = pages.load(Ordering::SeqCst);
        sweep(&world, &reactor).await;
        assert_eq!(pages.load(Ordering::SeqCst), read, "{mode}");

        let told = wakes(&world).await;
        assert_eq!(summaries(&world).await, ["#7: new comments"], "{mode}");
        if !is_single {
            for part in ["3 new comments", "Eleventh reply.", "Twelfth reply."] {
                assert_has(&told[0], part);
            }
        }
        let watch = watch_of(&world, THREAD).await;
        assert_eq!(watch["remarksThrough"], latest, "{mode}");
        assert_eq!(watch["remarkIds"], json!(["review-1"]), "{mode}");
        assert_eq!(watch["headSha"], "abc1234def", "{mode}");
        assert_eq!(watch["failedChecks"], json!(["lint"]), "{mode}");
        assert_eq!(watch["wakes"], 1, "{mode}");
    }
}
