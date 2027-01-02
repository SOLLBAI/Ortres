#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpResponse};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_api::testing::credentials;
use crate::server_pull_request_provider::ProviderCheckReference;

const HOST: &str = "source.tanstack.com";

type Seen = Arc<Mutex<Vec<(String, String, Option<Value>)>>>;

/// A source that answers each read by its path, a 404 for any other, and takes every write.
fn provider(routes: Vec<(String, Value)>) -> (TanStackSourcePullRequestProvider, Seen) {
    let seen: Seen = Arc::default();
    let recorded = Arc::clone(&seen);
    let client: HttpClient = Arc::new(move |request| {
        let url = request.url.to_string();
        let path = url
            .split_once("/api/v1")
            .map_or_else(|| url.clone(), |(_, path)| path.to_owned());
        let body = (request.body.as_deref()).map(|body| serde_json::from_slice(body).unwrap());
        recorded
            .lock()
            .unwrap()
            .push((request.method.to_string(), path.clone(), body));
        let answer = routes.iter().find(|(route, _)| *route == path);
        let (status, text) = match answer {
            Some((_, value)) => (200, value.to_string()),
            None if request.method != Method::GET => (200, "{}".to_owned()),
            None => (404, "{}".to_owned()),
        };
        Box::pin(async move {
            Ok(HttpResponse {
                status,
                headers: Default::default(),
                body: stream::iter([Ok(text.into_bytes())]).boxed(),
            })
        })
    });
    let api = Arc::new(TanStackSourceApi::make(client, credentials()));
    let events: Events = Arc::new(|_| stream::empty().boxed());
    (TanStackSourcePullRequestProvider::make(api, events), seen)
}

fn repository(name: &str) -> ProviderRepositoryRef {
    ProviderRepositoryRef {
        cwd: "/repo".to_owned(),
        repository: name.to_owned(),
        host: HOST.to_owned(),
    }
}

/// Shaped like `GET /pulls/{n}` of a private pull request: its head is `owner:branch` in the
/// companion repository, and Source has stored no file or line counts for it.
fn private_pull() -> Value {
    json!({
        "number": 42,
        "title": "Fix the thing",
        "state": "open",
        "visibility": "private",
        "draft": false,
        "author": "bob",
        "head": "acme:fix/thing",
        "createdAt": 1_000,
        "body": null,
        "base": "main",
        "headRepo": "acme/web.private",
        "headSha": "c".repeat(40),
        "baseSha": "b".repeat(40),
        "mergeCommitSha": null,
        "mergedAt": null,
        "mergedBy": null,
        "mergeable": null,
        "changedFiles": null,
        "changedLines": null,
    })
}

fn responses() -> Vec<(String, Value)> {
    let files = json!({
        "baseSha": "b".repeat(40),
        "headSha": "c".repeat(40),
        "mergeBaseSha": "b".repeat(40),
        "available": true,
        "truncated": false,
        "files": [
            { "path": "a.ts", "status": "modified", "additions": 3, "deletions": 1 },
            { "path": "b.ts", "status": "added", "additions": 4, "deletions": 0 },
        ],
    });
    let checks = json!({ "checks": [], "upToDate": null, "mayMerge": true });
    let mut routes = vec![
        ("/repos/acme/web/pulls/42".to_owned(), private_pull()),
        ("/repos/acme/web/pulls/42/files".to_owned(), files),
        ("/repos/acme/web/pulls/42/checks".to_owned(), checks),
        (
            "/repos/acme/web/pulls/42/stack".to_owned(),
            json!({ "members": [] }),
        ),
        (
            format!("/repos/acme/web/check-runs?sha={}", "c".repeat(40)),
            json!([]),
        ),
    ];
    routes.push((
        "/repos/acme/web/ci/runs?pull=42&limit=30".to_owned(),
        json!({ "items": [], "next": null }),
    ));
    routes.push(("/user".to_owned(), json!({ "username": "alice" })));
    routes
}

// TanStackSourcePullRequestProvider.test.ts:100, a client without this host's definition
// percent-encodes the owner's `@`; stored links keep the web's own spelling.
#[tokio::test]
async fn reads_a_private_pull_request_of_each_spelling() {
    for name in ["acme/web", "@acme/web", "%40acme/web"] {
        let (provider, _) = provider(responses());
        let detail = provider
            .get_change_request(&repository(name), 42)
            .await
            .unwrap();
        assert_eq!(detail.url, format!("https://{HOST}/@acme/web/pull/42"));
        assert_eq!(detail.visibility.as_deref(), Some("private"));
        assert_eq!(detail.head_branch, "fix/thing");
        assert_eq!(
            detail.head_repository_name_with_owner.as_deref(),
            Some("acme/web.private")
        );
        // Source stores no counts for it, so they come from its files.
        assert_eq!(
            (detail.changed_files, detail.additions, detail.deletions),
            (2, 7, 1)
        );
        let checks = provider
            .get_change_request_checks(&repository(name), 42)
            .await
            .unwrap();
        assert_eq!(checks.state, "open");
        assert_eq!(checks.checks, detail.checks);
    }
}

#[tokio::test]
async fn lists_by_filter_and_reads_each_row_in_full() {
    let row = json!({
        "number": 42, "title": "T", "state": "closed", "draft": false, "author": "bob",
        "head": "fix", "createdAt": 1_000,
    });
    let mut routes = responses();
    routes.push((
        "/repos/acme/web/pulls?query=thing&author=alice&label=bug&draft=false&state=closed"
            .to_owned(),
        json!({ "items": [row], "next": null }),
    ));
    let (provider, seen) = provider(routes);
    let filters = PullRequestListFilters {
        draft: Some("exclude".to_owned()),
        labels: Some(vec![vec!["bug".to_owned()]]),
        author: Some("@me".to_owned()),
        ..Default::default()
    };
    // A closed row is read, then dropped from a listing of merged ones.
    let list = |state: &'static str| {
        let (provider, filters) = (&provider, &filters);
        async move {
            provider
                .list_change_requests(
                    &repository("acme/web"),
                    state,
                    PullRequestInvolvement::All,
                    "alice",
                    10,
                    Some(" thing "),
                    None,
                    Some(filters),
                )
                .await
                .unwrap()
        }
    };
    assert!(list("merged").await.items.is_empty());
    let closed = list("closed").await;
    assert_eq!(closed.items.len(), 1);
    assert_eq!(closed.items[0].base_branch, "main");
    assert_eq!(closed.resume_after, None);
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn reads_the_viewer_once_and_refuses_an_authors_approval() {
    let (provider, seen) = provider(responses());
    let viewer = provider.get_viewer(None).await.unwrap();
    assert_eq!(viewer, "alice");
    assert_eq!(
        provider.viewer_of("SOURCE.tanstack.com").await.unwrap(),
        "alice"
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    let pull: SourcePullDetail = serde_json::from_value(private_pull()).unwrap();
    assert_eq!(permissions_of(&pull, Some("Bob")).verdicts, ["comment"]);
    assert_eq!(
        permissions_of(&pull, Some("alice")).actions,
        [
            "draft",
            "close",
            "merge",
            "update-branch",
            "enable-auto-merge"
        ]
    );
}

#[tokio::test]
async fn merges_at_the_head_it_read() {
    let (provider, seen) = provider(responses());
    let input = repository("acme/web");
    let pull = PullRef {
        input: &input,
        number: 42,
    };
    provider
        .merge(pull, Some(PullRequestMergeMethod::Squash), None)
        .await
        .unwrap();
    assert_eq!(
        seen.lock().unwrap().last().unwrap(),
        &(
            "PUT".to_owned(),
            "/repos/acme/web/pulls/42/merge".to_owned(),
            Some(json!({ "merge_method": "squash", "sha": "c".repeat(40) })),
        )
    );
}

#[tokio::test]
async fn refuses_a_repository_elsewhere() {
    let (provider, seen) = provider(Vec::new());
    let mut input = repository("acme/web");
    input.host = "github.com".to_owned();
    let error = provider.get_change_request(&input, 1).await.unwrap_err();
    assert_eq!(
        error.detail,
        "TanStack Source serves owner/name repositories on source.tanstack.com."
    );
    assert!(seen.lock().unwrap().is_empty());
}

fn check(name: &str, url: Option<String>) -> ProviderCheckReference {
    ProviderCheckReference {
        name: name.to_owned(),
        url,
        native_id: None,
    }
}

fn ci_url() -> String {
    format!("https://{HOST}/@acme/web/ci/0123abcd-0000?job=build")
}

// TanStackSourcePullRequestProvider.test.ts:124
#[tokio::test]
async fn reads_the_comments_of_a_timeline_that_also_holds_events() {
    let mut routes = responses();
    routes.push((
        "/repos/acme/web/issues/42".to_owned(),
        json!({
            "timeline": [
                { "id": 1, "comment": "Looks good", "author": "alice", "at": 2_000 },
                { "event": "head_updated", "actor": "bob", "at": 3_000 },
            ],
            "next": null,
        }),
    ));
    // Without its commits the conversation still reads.
    routes.push(("/repos/acme/web/pulls/42/comments".to_owned(), json!([])));
    let (provider, _) = provider(routes);
    let activity = provider
        .get_change_request_activity(&repository("acme/web"), 42)
        .await
        .unwrap();
    let bodies: Vec<_> = (activity.comments.iter())
        .map(|comment| comment.body.as_str())
        .collect();
    assert_eq!(bodies, ["Looks good"]);
    assert!(activity.commits.is_empty());
}

#[tokio::test]
async fn names_the_files_a_cut_off_patch_leaves_out() {
    let mut routes = responses();
    routes.push((
        "/repos/acme/web/pulls/42/diff".to_owned(),
        json!({
            "baseSha": null, "headSha": null, "mergeBaseSha": null, "available": true,
            "truncated": false,
            "patch": "diff --git a/a.ts b/a.ts\n+x\n",
        }),
    ));
    let (provider, _) = provider(routes);
    let input = repository("acme/web");
    let slice = provider.get_diff(&input, 42, None, None).await.unwrap();
    assert!(slice.truncated);
    let omitted = slice.omitted_file_stats.unwrap();
    assert_eq!(
        (omitted[0].path.as_str(), omitted[0].additions),
        ("b.ts", 4)
    );
    let one = provider
        .get_diff(&input, 42, None, Some("b.ts"))
        .await
        .unwrap();
    assert_eq!((one.patch.as_str(), one.truncated), ("", false));
    let error = provider
        .get_diff(&input, 42, Some("abc"), None)
        .await
        .unwrap_err();
    assert_eq!(
        error.detail,
        "TanStack Source cannot show one commit's diff here yet."
    );
    let paths = provider
        .get_diff_file_paths(&input, 42, None)
        .await
        .unwrap();
    assert_eq!(paths.files[1].old_path, "b.ts");
    let stats = provider.get_file_stats(&input, 42).await.unwrap();
    assert_eq!(stats.files.len(), 2);
}

#[tokio::test]
async fn reads_a_new_files_contents_from_the_head_repository() {
    let mut routes = responses();
    routes.push((
        format!(
            "/repos/acme/web.private/contents/dir/a%20b.ts?ref={}",
            "c".repeat(40)
        ),
        json!({ "binary": false, "truncated": false, "content": "new" }),
    ));
    routes.push((
        format!("/repos/acme/web/contents/logo.png?ref={}", "b".repeat(40)),
        json!({ "binary": true, "truncated": false, "content": null }),
    ));
    let (provider, _) = provider(routes);
    let input = repository("acme/web");
    let contents = provider
        .get_diff_file_contents(&input, 42, None, "new", "dir/a b.ts", "dir/a b.ts")
        .await
        .unwrap();
    assert_eq!(
        (
            contents.old_contents.as_str(),
            contents.new_contents.as_str()
        ),
        ("", "new")
    );
    let error = provider
        .get_diff_file_contents(&input, 42, None, "deleted", "logo.png", "logo.png")
        .await
        .unwrap_err();
    assert_eq!(error.detail, "logo.png is too large or binary to show.");
}

#[tokio::test]
async fn reads_the_log_of_a_source_check_and_says_why_others_have_none() {
    let mut routes = responses();
    let logs = "/repos/acme/web/ci/runs/0123abcd-0000/jobs/build/logs";
    routes.push((format!("{logs}?from=1&to=1"), json!("line")));
    let (provider, _) = provider(routes);
    let input = repository("acme/web");
    let read = provider
        .get_check_logs(
            &input,
            &[check("build", Some(ci_url())), check("other", None)],
            10,
        )
        .await
        .unwrap();
    assert_eq!(read[0].log.as_deref(), Some("\"line\""));
    assert_eq!(read[1].log, None);
    assert!(read[1].detail.as_deref().unwrap().contains("Open its url."));
    let reruns = provider
        .rerun_checks(
            &input,
            &[
                check("build", Some(ci_url())),
                check("again", Some(ci_url())),
                check("other", None),
            ],
        )
        .await
        .unwrap();
    let ran: Vec<bool> = reruns.iter().map(|rerun| rerun.rerun).collect();
    assert_eq!(ran, [true, true, false]);
}

#[tokio::test]
async fn sends_each_action_to_its_own_route() {
    let (provider, seen) = provider(responses());
    let input = repository("acme/web");
    let pulls = "/repos/acme/web/pulls/42";
    for action in [
        PullRequestAction::Draft,
        PullRequestAction::Close,
        PullRequestAction::UpdateBranch,
        PullRequestAction::DisableAutoMerge,
    ] {
        provider
            .run_action(&input, 42, action, None, None, None)
            .await
            .unwrap();
    }
    let error = provider
        .run_action(&input, 42, PullRequestAction::Revert, None, None, None)
        .await
        .unwrap_err();
    assert_eq!(error.detail, "TanStack Source cannot revert from Ortres.");
    provider
        .set_labels(&input, 42, &["needs design".to_owned()], false)
        .await
        .unwrap();
    provider
        .reply_to_thread(&input, 42, "7", "ok")
        .await
        .unwrap();
    provider
        .submit_review(&input, 42, PullRequestReviewVerdict::Approve, "", &[])
        .await
        .unwrap();
    for refused in [
        provider.reply_to_thread(&input, 42, "x", "ok").await,
        provider.update_comment(&input, "1a", "ok").await,
        provider.set_thread_resolution(&input, 42, "", true).await,
        provider.set_reaction(),
    ] {
        assert!(refused.is_err());
    }
    let writes: Vec<_> = (seen.lock().unwrap().iter())
        .filter(|(method, _, _)| method != "GET")
        .cloned()
        .collect();
    let write = |method: &str, path: String, body: Option<Value>| (method.to_owned(), path, body);
    assert_eq!(
        writes,
        [
            write("DELETE", format!("{pulls}/ready"), None),
            write(
                "PATCH",
                pulls.to_owned(),
                Some(json!({ "state": "closed" }))
            ),
            write(
                "POST",
                format!("{pulls}/update-branch"),
                Some(json!({ "rebase": false, "sha": "c".repeat(40) })),
            ),
            write("DELETE", format!("{pulls}/auto-merge"), None),
            write(
                "DELETE",
                "/repos/acme/web/issues/42/labels/needs%20design".to_owned(),
                None,
            ),
            write(
                "POST",
                format!("{pulls}/comments"),
                Some(json!({ "replyTo": 7, "body": "ok" })),
            ),
            write(
                "POST",
                format!("{pulls}/reviews"),
                Some(json!({ "verdict": "approved" })),
            ),
        ]
    );
}

#[tokio::test]
async fn marks_the_labels_a_pull_request_already_has() {
    let mut routes = responses();
    routes.retain(|(path, _)| path != "/repos/acme/web/pulls/42");
    let mut pull = private_pull();
    pull["labels"] = json!(["bug"]);
    routes.push(("/repos/acme/web/pulls/42".to_owned(), pull));
    routes.push((
        "/repos/acme/web/labels".to_owned(),
        json!([{ "name": "bug", "color": "f00" }, { "name": "docs", "color": null }]),
    ));
    let (provider, _) = provider(routes);
    let input = repository("acme/web");
    let candidates = provider.list_label_candidates(&input, 42).await.unwrap();
    let applied: Vec<bool> = (candidates.candidates.iter())
        .map(|label| label.is_applied)
        .collect();
    assert_eq!(applied, [true, false]);
    let listed = provider.list_repository_labels(&input).await.unwrap();
    assert_eq!(listed.items.len(), 2);
    assert!(
        provider
            .get_change_request_stack(&input, 42)
            .await
            .unwrap()
            .is_none()
    );
}
