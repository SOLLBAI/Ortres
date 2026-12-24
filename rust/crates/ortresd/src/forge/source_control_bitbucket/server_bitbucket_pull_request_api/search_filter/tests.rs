#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_bitbucket::server_bitbucket_api::origin_of::test_layer::{
    Layer, LayerInput, Reply, make_layer, reply,
};
use crate::forge::source_control_github::server_git_hub_rest::HttpRequest;

const BASE: &str = "https://api.test.local/2.0";

struct Test {
    layer: Layer,
    api: LiveBitbucketPullRequestApi,
    context: BitbucketRequestContext,
}

impl Test {
    fn url(&self, index: usize) -> String {
        let url = self.layer.urls()[index].clone();
        url.strip_prefix(BASE).map(str::to_owned).unwrap_or(url)
    }

    fn filter(&self, index: usize) -> String {
        let url = reqwest::Url::parse(&self.layer.urls()[index]).unwrap();
        url.query_pairs()
            .find(|(name, _)| name == "q")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default()
    }

    /// Method, path and body of one request.
    fn sent(&self, index: usize) -> (String, String, String) {
        let requests = self.layer.requests.lock().unwrap();
        let request = &requests[index];
        let body = request.body.clone().unwrap_or_default();
        (
            request.method.to_string(),
            request.url.strip_prefix(BASE).unwrap().to_owned(),
            String::from_utf8(body).unwrap(),
        )
    }

    fn count(&self) -> usize {
        self.layer.urls().len()
    }
}

fn layer(respond: impl Fn(&HttpRequest) -> Reply + Send + Sync + 'static) -> Test {
    let layer = make_layer(LayerInput::default(), respond);
    Test {
        api: LiveBitbucketPullRequestApi::make(Arc::clone(&layer.api)),
        layer,
        context: BitbucketRequestContext {
            credential_scope: "default".to_owned(),
            interactive: true,
        },
    }
}

/// Answers the requests in order, repeating the last answer.
fn answering(answers: Vec<(u16, String)>) -> Test {
    let next = AtomicUsize::new(0);
    layer(move |_| {
        let index = next.fetch_add(1, Ordering::SeqCst).min(answers.len() - 1);
        reply(answers[index].0, &answers[index].1)
    })
}

fn bodies(answers: &[String]) -> Test {
    answering(answers.iter().map(|body| (200, body.clone())).collect())
}

fn row(id: i64) -> Value {
    json!({
        "id": id,
        "title": format!("Pull request {id}"),
        "state": "OPEN",
        "created_on": "2026-06-16T05:04:32+00:00",
        "updated_on": "2026-06-16T05:04:33+00:00",
        "source": { "branch": { "name": "feat/page" } },
        "destination": { "branch": { "name": "master" } },
        "links": { "html": { "href": format!("https://bitbucket.org/acme/web/pull-requests/{id}") } },
    })
}

fn page(count: i64, first: i64, next: Option<&str>) -> String {
    let values: Vec<Value> = (first..first + count).map(row).collect();
    let mut page = json!({ "pagelen": 50, "size": count, "values": values });
    if let Some(next) = next {
        page["next"] = json!(next);
    }
    page.to_string()
}

fn pull_request_json(overrides: Value) -> String {
    let mut pull = row(7);
    pull["author"] = json!({ "uuid": "{bilal}", "nickname": "bilal" });
    for (name, value) in overrides.as_object().unwrap() {
        pull[name] = value.clone();
    }
    pull.to_string()
}

fn listing(limit: usize) -> ListPullRequestsInput {
    ListPullRequestsInput {
        repository: "acme/web".to_owned(),
        state: "open".to_owned(),
        limit,
        ..Default::default()
    }
}

fn one(number: i64) -> PullRequestInput {
    PullRequestInput {
        repository: "acme/web".to_owned(),
        number,
    }
}

fn two_pages() -> Test {
    let next = format!("{BASE}/repositories/acme/web/pullrequests?page=2");
    bodies(&[page(50, 1, Some(&next)), page(50, 51, None)])
}

// BitbucketPullRequestApi.test.ts:75
#[tokio::test]
async fn follows_the_cursor_bitbucket_sends_rather_than_counting_offsets() {
    let test = two_pages();
    let batch = (test.api.list_pull_requests(&test.context, listing(100)))
        .await
        .unwrap();
    assert_eq!((batch.items.len(), batch.truncated), (100, false));
    assert_eq!(test.url(1), "/repositories/acme/web/pullrequests?page=2");
}

// BitbucketPullRequestApi.test.ts:96
#[tokio::test]
async fn counts_the_rows_it_walked_past_as_more_to_come() {
    let test = two_pages();
    let batch = (test.api.list_pull_requests(&test.context, listing(99)))
        .await
        .unwrap();
    assert_eq!((batch.items.len(), batch.truncated), (99, true));
}

// BitbucketPullRequestApi.test.ts:115
#[tokio::test]
async fn escapes_a_quote_and_a_backslash_so_a_search_cannot_reshape_the_filter() {
    let test = bodies(&[page(0, 1, None)]);
    let input = ListPullRequestsInput {
        query: Some(r#"a\" OR state = "MERGED""#.to_owned()),
        ..listing(50)
    };
    (test.api.list_pull_requests(&test.context, input))
        .await
        .unwrap();
    let literal = r#"a\\\" OR state = \"MERGED\""#;
    assert_eq!(
        test.filter(0),
        format!("(title ~ \"{literal}\" OR description ~ \"{literal}\")")
    );
}

// BitbucketPullRequestApi.test.ts:132
#[tokio::test]
async fn narrows_by_the_readers_words_and_by_where_it_left_off_at_once() {
    let test = bodies(&[page(0, 1, None)]);
    let input = ListPullRequestsInput {
        query: Some("page".to_owned()),
        cursor: Some(ProviderListCursor {
            updated_before: "2026-07-02T00:00:00+00:00".to_owned(),
            delivered: 50,
            seen_at: None,
            resume_after: None,
        }),
        ..listing(50)
    };
    (test.api.list_pull_requests(&test.context, input))
        .await
        .unwrap();
    assert_eq!(
        test.filter(0),
        r#"(title ~ "page" OR description ~ "page") AND updated_on < 2026-07-02T00:00:00.001Z"#
    );
}

// BitbucketPullRequestApi.test.ts:151
#[tokio::test]
async fn narrows_by_author_and_draft_state_in_the_same_query() {
    let test = bodies(&[page(0, 1, None)]);
    let input = ListPullRequestsInput {
        author: Some("ana\"".to_owned()),
        draft: Some(false),
        ..listing(50)
    };
    (test.api.list_pull_requests(&test.context, input))
        .await
        .unwrap();
    assert_eq!(
        test.filter(0),
        r#"(author.nickname = "ana\"" OR author.display_name = "ana\"") AND draft = false"#
    );
}

// BitbucketPullRequestApi.test.ts:170
#[tokio::test]
async fn refuses_a_repository_that_is_not_workspace_and_slug() {
    let test = bodies(&[String::new()]);
    let input = ListPullRequestsInput {
        repository: "acme/team/web".to_owned(),
        ..listing(50)
    };
    let error = (test.api.list_pull_requests(&test.context, input))
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "BitbucketRepositoryUnsupportedError");
    assert_eq!(test.count(), 0);
}

// BitbucketPullRequestApi.test.ts:183
#[tokio::test]
async fn refuses_a_commit_that_is_not_a_sha_rather_than_reading_it_into_a_url() {
    let test = bodies(&[String::new()]);
    let input = GetPullRequestDiffInput {
        repository: "acme/web".to_owned(),
        number: 7,
        commit: Some("../../acme/other/diff/deadbeef".to_owned()),
    };
    let error = (test.api.get_pull_request_diff(&test.context, input))
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "BitbucketDiffCommitError");
    assert_eq!(test.count(), 0);
}

fn revisions(number: i64, paths: &[&str]) -> GetFileRevisionsInput {
    GetFileRevisionsInput {
        repository: "acme/web".to_owned(),
        number,
        paths: paths.iter().map(|path| (*path).to_owned()).collect(),
    }
}

fn map(entries: &[(&str, &str)]) -> HashMap<String, String> {
    (entries.iter())
        .map(|(path, revision)| ((*path).to_owned(), (*revision).to_owned()))
        .collect()
}

// BitbucketPullRequestApi.test.ts:201
#[tokio::test]
async fn reads_every_file_version_the_patch_states_not_only_the_paths_asked_about() {
    let patch = [
        "diff --git a/a.ts b/a.ts",
        "index 1111111..2222222 100644",
        "--- a/a.ts",
        "+++ b/a.ts",
        "@@ -1 +1 @@",
        "-a",
        "+b",
        "diff --git a/b.ts b/b.ts",
        "index 3333333..4444444 100644",
        "--- a/b.ts",
        "+++ b/b.ts",
        "@@ -1 +1 @@",
        "-c",
        "+d",
        "",
    ]
    .join("\n");
    let test = bodies(&[patch]);
    let input = revisions(71, &["a.ts", "missing.ts"]);
    let found = (test.api.get_file_revisions(&test.context, input))
        .await
        .unwrap();
    assert_eq!(
        found.revisions,
        map(&[("a.ts", "2222222"), ("b.ts", "4444444"), ("missing.ts", "")])
    );
    assert!(found.complete);
    assert_eq!(test.url(0), "/repositories/acme/web/pullrequests/71/diff");
}

// BitbucketPullRequestApi.test.ts:248
#[tokio::test]
async fn says_nothing_about_the_files_past_the_end_of_a_patch_it_could_not_read_whole() {
    let mut patch =
        "diff --git a/a.ts b/a.ts\nindex 1111111..2222222 100644\n@@ -1 +1 @@\n".to_owned();
    patch.push_str(&"+x\n".repeat(DIFF_MAX_BYTES / 3 + 1));
    let test = bodies(&[patch]);
    let input = revisions(72, &["a.ts", "past-the-cut.ts"]);
    let found = (test.api.get_file_revisions(&test.context, input))
        .await
        .unwrap();
    assert_eq!(found.revisions, map(&[("a.ts", "2222222")]));
    assert!(!found.complete);
}

// BitbucketPullRequestApi.test.ts:269
#[tokio::test]
async fn returns_the_complete_commit_timeline_oldest_first_across_pages() {
    let next = format!("{BASE}/commits?page=2");
    let commit = |hash: &str, message: &str, day: u8| json!({ "hash": hash, "message": message, "date": format!("2026-07-0{day}T00:00:00Z") });
    let test = bodies(&[
        json!({ "values": [commit("ddd", "fourth", 4), commit("ccc", "third", 3)], "next": next })
            .to_string(),
        json!({ "values": [commit("bbb", "second", 2), commit("aaa", "first", 1)] }).to_string(),
    ]);
    let commits = (test.api.list_commits(&test.context, one(7)))
        .await
        .unwrap();
    let oids: Vec<&str> = commits.iter().map(|commit| commit.oid.as_str()).collect();
    assert_eq!(oids, ["aaa", "bbb", "ccc", "ddd"]);
    assert_eq!(test.url(1), "/commits?page=2");
}

// BitbucketPullRequestApi.test.ts:308
#[tokio::test]
async fn posts_a_comment_as_a_json_document_so_the_body_stays_text() {
    let test = bodies(&["{}".to_owned()]);
    let input = CommentInput {
        repository: "acme/web".to_owned(),
        number: 7,
        body: "true".to_owned(),
    };
    test.api.comment(&test.context, input).await.unwrap();
    assert_eq!(
        test.sent(0),
        (
            "POST".to_owned(),
            "/repositories/acme/web/pullrequests/7/comments".to_owned(),
            r#"{"content":{"raw":"true"}}"#.to_owned()
        )
    );
}

// BitbucketPullRequestApi.test.ts:323
#[tokio::test]
async fn asks_for_the_time_a_pull_request_closed_which_bitbucket_leaves_out_by_default() {
    let test = bodies(&[pull_request_json(json!({
        "state": "MERGED",
        "closed_on": "2025-06-16T23:40:46.222238+00:00",
    }))]);
    let pull = (test.api.get_pull_request(&test.context, one(7)))
        .await
        .unwrap();
    assert_eq!(
        test.url(0),
        "/repositories/acme/web/pullrequests/7?fields=%2Bclosed_on"
    );
    assert_eq!(pull.closed_at.as_deref(), Some("2025-06-16T23:40:46.222Z"));
}

// BitbucketPullRequestApi.test.ts:341
#[tokio::test]
async fn stops_the_comment_walk_at_its_bound_and_says_the_conversation_was_cut_short() {
    let test = bodies(&[json!({
        "next": format!("{BASE}/comments?page=2"),
        "values": [{
            "id": 10,
            "content": { "raw": "again" },
            "created_on": "2026-06-16T05:04:32+00:00",
        }],
    })
    .to_string()]);
    let list = (test.api.list_comments(&test.context, one(7)))
        .await
        .unwrap();
    assert_eq!(test.count(), 10);
    assert!(list.truncated);
}

// BitbucketPullRequestApi.test.ts:368
#[tokio::test]
async fn reassembles_a_thread_from_the_flat_comment_list_replies_included() {
    let comment = |id: i64, raw: &str, user: &str, hour: u8| {
        json!({
            "id": id,
            "content": { "raw": raw },
            "user": { "nickname": user },
            "created_on": format!("2026-06-16T0{hour}:04:32+00:00"),
        })
    };
    let mut root = comment(10, "rename this", "bilal", 5);
    root["inline"] = json!({ "path": "src/a.ts", "to": 12, "from": null });
    root["resolution"] = json!({ "type": "pullrequest_comment_resolution" });
    let mut reply = comment(11, "done", "julius", 6);
    reply["parent"] = json!({ "id": 10 });
    let mut thanks = comment(12, "thanks", "bilal", 7);
    thanks["parent"] = json!({ "id": 11 });
    let values = [root, reply, thanks, comment(13, "ship it", "bilal", 8)];
    let test = bodies(&[json!({ "values": values }).to_string()]);
    let list = (test.api.list_comments(&test.context, one(7)))
        .await
        .unwrap();
    let threads = serde_json::to_value(&list.threads).unwrap();
    assert_eq!(list.threads.len(), 1);
    for (name, value) in [
        ("id", json!("10")),
        ("path", json!("src/a.ts")),
        ("line", json!(12)),
        ("side", json!("right")),
        ("isResolved", json!(true)),
    ] {
        assert_eq!(threads[0][name], value, "{name}");
    }
    let ids: Vec<Value> = (threads[0]["comments"].as_array().unwrap().iter())
        .map(|comment| comment["id"].clone())
        .collect();
    assert_eq!(ids, [json!("10"), json!("11"), json!("12")]);
}

fn repository(name: &str) -> RepositoryInput {
    RepositoryInput {
        repository: name.to_owned(),
    }
}

// BitbucketPullRequestApi.test.ts:428
#[tokio::test]
async fn asks_for_the_credentials_permission_on_this_repository_and_nobody_elses() {
    let test = bodies(&[
        json!({ "values": [{ "type": "repository_permission", "permission": "read" }] })
            .to_string(),
    ]);
    let input = repository("acme/web");
    let allowed = (test.api.get_repository_permission(&test.context, input))
        .await
        .unwrap();
    assert!(!allowed);
    assert_eq!(
        test.url(0).split('?').next(),
        Some("/user/workspaces/acme/permissions/repositories")
    );
    assert_eq!(test.filter(0), r#"repository.full_name="acme/web""#);
}

// BitbucketPullRequestApi.test.ts:448
#[tokio::test]
async fn escapes_a_repository_name_before_it_goes_inside_a_filter_literal() {
    let test = bodies(&[json!({ "values": [] }).to_string()]);
    let input = repository("acme/we\"b");
    (test.api.get_repository_permission(&test.context, input))
        .await
        .unwrap();
    assert_eq!(test.filter(0), r#"repository.full_name="acme/we\"b""#);
}

// BitbucketPullRequestApi.test.ts:467
#[tokio::test]
async fn reads_http_403_404_and_410_from_the_permissions_endpoint_as_an_unknown_permission() {
    for status in [403, 404, 410] {
        let test = answering(vec![(status, String::new())]);
        let input = repository("acme/web");
        let allowed = (test.api.get_repository_permission(&test.context, input))
            .await
            .unwrap();
        assert!(allowed, "{status}");
    }
}

// BitbucketPullRequestApi.test.ts:477
#[tokio::test]
async fn still_fails_the_permission_read_on_http_401_and_500() {
    for status in [401, 500] {
        let test = answering(vec![(status, String::new())]);
        let input = repository("acme/web");
        let error = (test.api.get_repository_permission(&test.context, input))
            .await
            .unwrap_err();
        assert!(
            matches!(
                error,
                BitbucketPullRequestApiError::BitbucketApiError(
                    crate::forge::source_control_bitbucket::server_bitbucket_api::BitbucketApiError::BitbucketResponseError {
                        status: found, ..
                    }
                ) if found == i64::from(status)
            ),
            "{status}"
        );
    }
}

// BitbucketPullRequestApi.test.ts:488
#[tokio::test]
async fn reads_the_workspaces_people_and_marks_whoever_is_already_a_reviewer() {
    let test = layer(|request| {
        let user = |name: &str| json!({ "uuid": format!("{{{name}}}"), "nickname": name });
        let body = if request.url.contains("/members") {
            json!({ "values": [
                { "user": user("bilal") }, { "user": user("octocat") }, { "user": user("hubot") },
            ] })
            .to_string()
        } else {
            pull_request_json(json!({ "reviewers": [user("octocat")] }))
        };
        reply(200, &body)
    });
    let list = (test.api.list_reviewer_candidates(&test.context, one(7)))
        .await
        .unwrap();
    assert!(
        (0..test.count()).any(|index| test.url(index) == "/workspaces/acme/members?pagelen=50")
    );
    let candidates: Vec<(&str, bool)> = (list.candidates.iter())
        .map(|candidate| (candidate.id.as_str(), candidate.is_requested))
        .collect();
    assert_eq!(candidates, [("{octocat}", true), ("{hubot}", false)]);
    assert!(!list.truncated);
}

// BitbucketPullRequestApi.test.ts:511
#[tokio::test]
async fn writes_the_reviewer_set_back_with_the_one_being_asked_added_to_it() {
    let test = bodies(&[
        pull_request_json(json!({ "reviewers": [{ "uuid": "{octocat}", "nickname": "octocat" }] })),
        "{}".to_owned(),
    ]);
    let input = SetReviewerRequestInput {
        repository: "acme/web".to_owned(),
        number: 7,
        reviewers: vec!["{hubot}".to_owned()],
        requested: true,
    };
    (test.api.set_reviewer_request(&test.context, input))
        .await
        .unwrap();
    assert_eq!(
        test.sent(1),
        (
            "PUT".to_owned(),
            "/repositories/acme/web/pullrequests/7".to_owned(),
            r#"{"reviewers":[{"uuid":"{octocat}"},{"uuid":"{hubot}"}]}"#.to_owned()
        )
    );
}
