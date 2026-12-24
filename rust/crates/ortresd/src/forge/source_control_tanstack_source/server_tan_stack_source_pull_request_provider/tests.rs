#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpResponse};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_api::testing::credentials;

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
