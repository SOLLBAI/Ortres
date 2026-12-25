#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `PullRequestService.test.ts`, lines 4484 to 5636.

use std::collections::BTreeMap;

use ortres_store::pull_request_files_viewed::MAX_FILES_VIEWED_ROWS;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::provider_api::ProviderMethod;
use super::super::pull_request_merge_event::support::*;

const JULY_2: &str = "2026-07-02T00:00:00Z";

fn project_a() -> Value {
    github("p1", "web", "/a", "acme/web")
}

fn slice(patch: &str, next_cursor: Value) -> Value {
    json!({ "patch": patch, "truncated": false, "nextCursor": next_cursor })
}

fn states(files: &[(&str, &str)]) -> Value {
    files
        .iter()
        .map(|(path, state)| json!({ "path": path, "state": state }))
        .collect()
}

/// `{ ...reference, files }`, each `(path, viewed)`.
fn presses(reference: &Value, files: &[(&str, bool)]) -> Value {
    let files: Vec<Value> = files
        .iter()
        .map(|(path, viewed)| json!({ "path": path, "viewed": viewed }))
        .collect();
    with(reference, json!({ "files": files }))
}

async fn viewed(service: &Harness, reference: &Value) -> Value {
    service.files_viewed(reference).await.unwrap()["files"].clone()
}

async fn viewed_by_path(service: &Harness, reference: &Value) -> Value {
    let mut files = viewed(service, reference).await;
    let list = files.as_array_mut().unwrap();
    list.sort_by_key(|file| file["path"].as_str().unwrap().to_owned());
    files
}

async fn invalidate(service: &Harness, reference: &Value) {
    let input = json!({ "reference": reference });
    service.invalidate(&input, true).await;
}

// PullRequestService.test.ts:4484
#[tokio::test]
async fn partial_host_viewed_writes_invalidate_marks_but_keep_the_diff_cached() {
    let diffs = Held::count();
    let first = Held::new("unviewed");
    let (counted, read, written) = (diffs.clone(), first.clone(), first.clone());
    let service = setup(
        [project_a()],
        [fake("github")
            .capable(json!({ "viewedFiles": "host" }))
            .says(ProviderMethod::GetDiff, move |_| {
                counted.add();
                slice("@@", Value::Null)
            })
            .says(ProviderMethod::GetFilesViewed, move |_| {
                let files = states(&[("a.ts", read.get()), ("b.ts", "unviewed")]);
                json!({ "files": files, "truncated": false })
            })
            .tries(ProviderMethod::SetFilesViewed, move |_| {
                written.set("viewed");
                let detail = "Second mutation refused";
                Err(provider_error("github", "setFilesViewed", "failed", detail))
            })],
    )
    .build();
    let wanted = with(&web_ref(), json!({ "number": 10 }));
    service.diff(&wanted).await.unwrap();
    assert_eq!(
        viewed(&service, &wanted).await,
        states(&[("a.ts", "unviewed"), ("b.ts", "unviewed")])
    );
    let both = presses(&wanted, &[("a.ts", true), ("b.ts", true)]);
    assert!(service.set_files_viewed(&both).await.is_err());
    service.diff(&wanted).await.unwrap();
    assert_eq!(diffs.get(), 1);
    assert_eq!(
        viewed(&service, &wanted).await,
        states(&[("a.ts", "viewed"), ("b.ts", "unviewed")])
    );
}

/// The revision the head has of each path; an unreadable one is left out of the answer.
#[derive(Clone)]
struct Head {
    revisions: Held<BTreeMap<String, String>>,
    unreadable: &'static [&'static str],
    asked: Held<Vec<Vec<String>>>,
}

impl Head {
    fn of(revisions: &[(&str, &str)]) -> Self {
        let revisions = revisions
            .iter()
            .map(|(path, revision)| ((*path).to_owned(), (*revision).to_owned()))
            .collect();
        Self {
            revisions: Held::new(revisions),
            unreadable: &[],
            asked: Held::list(),
        }
    }

    fn push(&self, path: &str, revision: &str) {
        let mut revisions = self.revisions.get();
        revisions.insert(path.to_owned(), revision.to_owned());
        self.revisions.set(revisions);
    }

    fn answer(&self, input: &Value) -> Value {
        let paths: Vec<String> = serde_json::from_value(input["paths"].clone()).unwrap();
        let held = self.revisions.get();
        let mut revisions = json!({});
        for path in &paths {
            if !self.unreadable.contains(&path.as_str()) {
                revisions[path] = json!(held.get(path).cloned().unwrap_or_default());
            }
        }
        self.asked.push(paths);
        json!({ "revisions": revisions })
    }
}

/// A host whose viewed files this environment keeps.
fn keeps_no_marks(kind: &str) -> Fake {
    fake(kind)
        .capable(json!({
            "actions": ["merge"],
            "viewedFiles": "environment",
            "edit": null,
            "withheldFileDiff": null,
        }))
        .says(ProviderMethod::GetFilesViewed, |_| {
            panic!("the host keeps no marks of its own")
        })
        .says(ProviderMethod::SetFilesViewed, |_| {
            panic!("the host keeps no marks of its own")
        })
}

/// `environmentViewedProvider`.
fn environment_viewed_provider(kind: &str, head: &Head) -> Fake {
    let head = head.clone();
    keeps_no_marks(kind)
        .answers(
            ProviderMethod::GetChangeRequestSummary,
            change_request(1, JULY_2),
        )
        .says(ProviderMethod::GetFileRevisions, move |input| {
            head.answer(input)
        })
}

fn on_gitlab() -> Value {
    hosted(
        "p1",
        "on gitlab",
        "/a",
        "group/project",
        "gitlab",
        "gitlab.com",
    )
}

/// `environmentViewedService`.
fn environment_viewed_service(head: &Head) -> Harness {
    let provider = environment_viewed_provider("gitlab", head);
    setup([on_gitlab()], [provider]).build()
}

/// `GITLAB_REFERENCE`.
fn gitlab_ref() -> Value {
    json!({ "projectId": "p1", "repository": "group/project", "number": 1 })
}

// PullRequestService.test.ts:4599
#[tokio::test]
async fn tracks_environment_viewed_files_by_revision_and_refuses_a_baseline_it_cannot_read() {
    let paths = [
        "alpha.ts",
        "beta.ts",
        "café notes.txt",
        "deleted.txt",
        "renamed.txt",
    ];
    let head = Head::of(&[
        ("alpha.ts", "b485fe5"),
        ("beta.ts", "5851425"),
        ("café notes.txt", "6dd9855"),
        ("deleted.txt", "0000000"),
        ("renamed.txt", ""),
    ]);
    let unreadable = Held::new(false);
    let reads = Held::count();
    let (fails, counted, current) = (unreadable.clone(), reads.clone(), head.clone());
    let provider = environment_viewed_provider("gitlab", &head).tries(
        ProviderMethod::GetFileRevisions,
        move |input| {
            counted.add();
            if fails.get() {
                let detail = "The diff exceeded the output limit.";
                return Err(provider_error(
                    "gitlab",
                    "getFileRevisions",
                    "failed",
                    detail,
                ));
            }
            Ok(with(&current.answer(input), json!({ "complete": true })))
        },
    );
    let service = setup([on_gitlab()], [provider]).build();
    let reference = gitlab_ref();
    let all = |alpha: &str| {
        let mut files = states(&paths.map(|path| (path, "viewed")));
        files[0]["state"] = json!(alpha);
        files
    };
    service
        .set_files_viewed(&presses(&reference, &paths.map(|path| (path, true))))
        .await
        .unwrap();
    assert_eq!(viewed_by_path(&service, &reference).await, all("viewed"));
    assert_eq!(reads.get(), 1);

    head.push("alpha.ts", "aabbccd");
    invalidate(&service, &reference).await;
    assert_eq!(viewed_by_path(&service, &reference).await, all("dismissed"));
    service
        .set_files_viewed(&presses(&reference, &[("beta.ts", false)]))
        .await
        .unwrap();
    let marked = viewed(&service, &reference).await;
    assert!(!pluck(&marked, "path").contains(&json!("beta.ts")));

    unreadable.set(true);
    invalidate(&service, &reference).await;
    service
        .set_files_viewed(&presses(&reference, &[("beta.ts", true)]))
        .await
        .unwrap();
    unreadable.set(false);
    invalidate(&service, &reference).await;
    let marked = viewed(&service, &reference).await;
    let marked = marked.as_array().unwrap();
    assert!(marked.contains(&json!({ "path": "beta.ts", "state": "viewed" })));
}

// PullRequestService.test.ts:4686
#[tokio::test]
async fn keeps_hosted_forgejo_marks_with_their_repository_instead_of_the_serving_checkout() {
    let checkout = |id: &str, root: &str, host: &str, repository: &str, remote_url: &str| {
        project(Project {
            id,
            title: id,
            root,
            repository: Some(repository),
            provider: Some("forgejo"),
            host: Some(host),
            remote_url: Some(remote_url),
        })
    };
    let head = Head::of(&[("same.ts", "blob")]);
    let service = setup(
        [checkout(
            "p1",
            "/first",
            "forge.example",
            "reviewer/first",
            "https://forge.example:3000/reviewer/first.git",
        )],
        [environment_viewed_provider("forgejo", &head)],
    )
    .resolve_handle(|_, context| refined(context, "forgejo", Some("https://forge.example:3000")));
    let projects = service.projects();
    let service = service.build();
    let first = json!({
        "projectId": "p1",
        "host": "forge.example:3000",
        "repository": "reviewer/first",
        "number": 1,
    });
    let second = with(&first, json!({ "repository": "reviewer/second" }));
    let marked = states(&[("same.ts", "viewed")]);
    let press = async |reference: &Value, viewed: bool| {
        let input = presses(reference, &[("same.ts", viewed)]);
        service.set_files_viewed(&input).await.unwrap();
    };
    press(&first, true).await;
    assert_eq!(viewed(&service, &second).await, json!([]));
    press(&second, true).await;
    press(&first, false).await;
    assert_eq!(viewed(&service, &second).await, marked);

    projects.push(checkout(
        "p2",
        "/second",
        "forge.example",
        "reviewer/second",
        "https://forge.example:3000/reviewer/second.git",
    ));
    let own = with(&second, json!({ "projectId": "p2" }));
    assert_eq!(viewed(&service, &own).await, marked);
    projects.push(checkout(
        "ssh",
        "/ssh",
        "ssh.forge.example",
        "reviewer/second",
        "git@ssh.forge.example:reviewer/second.git",
    ));
    let ssh = with(&second, json!({ "projectId": "ssh" }));
    assert_eq!(viewed(&service, &ssh).await, marked);
}

// PullRequestService.test.ts:4769
#[tokio::test]
async fn keeps_viewed_files_itself_for_a_host_that_keeps_none_of_its_own() {
    let head = Head::of(&[("src/a.ts", "blob-a"), ("src/b.ts", "blob-b")]);
    let service = environment_viewed_service(&head);
    let empty = service.files_viewed(&gitlab_ref()).await.unwrap();
    assert_eq!(empty, json!({ "files": [], "truncated": false }));
    assert!(head.asked.get().is_empty());

    let both = presses(&gitlab_ref(), &[("src/a.ts", true), ("src/b.ts", true)]);
    service.set_files_viewed(&both).await.unwrap();
    assert_eq!(
        viewed_by_path(&service, &gitlab_ref()).await,
        states(&[("src/a.ts", "viewed"), ("src/b.ts", "viewed")])
    );
    let marked = service.files_viewed(&gitlab_ref()).await.unwrap();
    assert_eq!(marked["truncated"], false);
    let mut asked = head.asked.get();
    asked.iter_mut().for_each(|paths| paths.sort());
    assert_eq!(asked, [["src/a.ts", "src/b.ts"]]);
}

// PullRequestService.test.ts:4808
#[tokio::test]
async fn records_shown_revisions_until_the_reader_ticks_the_pushed_version() {
    let head = Head::of(&[("src/a.ts", "pushed-a"), ("src/b.ts", "current-b")]);
    let service = environment_viewed_service(&head);
    let press = async |files: Value| {
        let input = with(&gitlab_ref(), json!({ "files": files }));
        service.set_files_viewed(&input).await.unwrap();
    };
    press(json!([
        { "path": "src/a.ts", "viewed": true, "revision": "shown-a" },
        { "path": "src/b.ts", "viewed": true },
    ]))
    .await;
    assert_eq!(head.asked.get(), [["src/b.ts"]]);
    invalidate(&service, &gitlab_ref()).await;
    assert_eq!(
        viewed(&service, &gitlab_ref()).await,
        states(&[("src/a.ts", "dismissed"), ("src/b.ts", "viewed")])
    );

    let reads = head.asked.get().len();
    head.push("src/a.ts", "pushed-a-again");
    press(json!([{ "path": "src/a.ts", "viewed": true, "revision": "pushed-a-again" }])).await;
    assert_eq!(head.asked.get().len(), reads);
    assert_eq!(
        viewed(&service, &gitlab_ref()).await,
        states(&[("src/a.ts", "viewed"), ("src/b.ts", "viewed")])
    );
}

// PullRequestService.test.ts:4845
#[tokio::test]
async fn keeps_a_deleted_file_cleared_which_the_head_has_no_version_of_at_all() {
    let service = environment_viewed_service(&Head::of(&[]));
    let gone = presses(&gitlab_ref(), &[("src/gone.ts", true)]);
    service.set_files_viewed(&gone).await.unwrap();
    invalidate(&service, &gitlab_ref()).await;
    assert_eq!(
        viewed(&service, &gitlab_ref()).await,
        states(&[("src/gone.ts", "viewed")])
    );
}

// PullRequestService.test.ts:4860
#[tokio::test]
async fn leaves_a_mark_alone_when_the_host_could_not_say_what_the_head_has_of_it() {
    let head = Head {
        unreadable: &["src/past-the-cut.ts"],
        ..Head::of(&[("src/a.ts", "blob-a"), ("src/past-the-cut.ts", "blob-b")])
    };
    let service = environment_viewed_service(&head);
    let files = [("src/a.ts", true), ("src/past-the-cut.ts", true)];
    service
        .set_files_viewed(&presses(&gitlab_ref(), &files))
        .await
        .unwrap();
    head.push("src/a.ts", "blob-a-again");
    invalidate(&service, &gitlab_ref()).await;
    assert_eq!(
        viewed_by_path(&service, &gitlab_ref()).await,
        states(&[("src/a.ts", "dismissed"), ("src/past-the-cut.ts", "viewed")])
    );
}

// PullRequestService.test.ts:4893
#[tokio::test]
async fn reports_a_file_pushed_to_after_the_diff_the_reader_ticked_was_drawn_as_changed() {
    let head = Head::of(&[("src/a.ts", "shown-a")]);
    let service = environment_viewed_service(&head);
    viewed(&service, &gitlab_ref()).await;
    service.clock.advance(61_000).await;
    head.push("src/a.ts", "pushed-a");
    let shown = json!([{ "path": "src/a.ts", "viewed": true, "revision": "shown-a" }]);
    service
        .set_files_viewed(&with(&gitlab_ref(), json!({ "files": shown })))
        .await
        .unwrap();
    invalidate(&service, &gitlab_ref()).await;
    assert_eq!(
        viewed(&service, &gitlab_ref()).await,
        states(&[("src/a.ts", "dismissed")])
    );
}

// PullRequestService.test.ts:4913
#[tokio::test]
async fn forgets_what_the_head_had_of_a_marked_file_once_a_mutation_moves_the_head() {
    let head = Head::of(&[("src/a.ts", "blob-a")]);
    let service = environment_viewed_service(&head);
    let press = presses(&gitlab_ref(), &[("src/a.ts", true)]);
    service.set_files_viewed(&press).await.unwrap();
    head.push("src/a.ts", "blob-a-again");
    let merge = with(&gitlab_ref(), json!({ "action": "merge" }));
    service.run_action(&merge).await.unwrap();
    assert_eq!(
        viewed(&service, &gitlab_ref()).await,
        states(&[("src/a.ts", "dismissed")])
    );
}

// PullRequestService.test.ts:4931
#[tokio::test]
async fn finishes_two_presses_on_one_file_in_the_order_they_were_made() {
    let (held, asked) = (Gate::new(), Gate::new());
    let (released, asks) = (held.clone(), asked.clone());
    let provider = keeps_no_marks("gitlab").runs(ProviderMethod::GetFileRevisions, move |_| {
        let (released, asks) = (released.clone(), asks.clone());
        async move {
            asks.open();
            released.wait().await;
            Ok(json!({ "revisions": { "src/a.ts": "blob-a" } }))
        }
    });
    let service = setup([on_gitlab()], [provider]).build();
    let press = |viewed: bool| {
        let service = (*service).clone();
        let input = presses(&gitlab_ref(), &[("src/a.ts", viewed)]);
        tokio::spawn(async move { service.set_files_viewed(&input).await })
    };
    let tick = press(true);
    asked.wait().await;
    service.clock.advance(1_000).await;
    let untick = press(false);
    service.clock.advance(1_000).await;
    held.open();
    tick.await.unwrap().unwrap();
    untick.await.unwrap().unwrap();
    assert_eq!(viewed(&service, &gitlab_ref()).await, json!([]));
}

// PullRequestService.test.ts:5037
#[tokio::test]
async fn keeps_the_marks_of_two_azure_repositories_of_the_same_name_apart() {
    let mut provider = keeps_no_marks("azure-devops").answers(
        ProviderMethod::GetFileRevisions,
        json!({ "revisions": { "src/a.ts": "blob-a" } }),
    );
    provider.keyed_by_canonical_key = true;
    let checkout = |id: &str, title: &str, root: &str, repository: &str| {
        hosted(id, title, root, repository, "azure-devops", "dev.azure.com")
    };
    let service = setup(
        [
            checkout("p1", "platform web", "/a", "acme/platform/_git/web"),
            checkout("p2", "other web", "/b", "acme/other/_git/web"),
        ],
        [provider],
    )
    .build();
    let platform = json!({ "projectId": "p1", "repository": "web", "number": 1 });
    let other = with(&platform, json!({ "projectId": "p2" }));
    let press = presses(&platform, &[("src/a.ts", true)]);
    service.set_files_viewed(&press).await.unwrap();
    assert_eq!(
        viewed(&service, &platform).await,
        states(&[("src/a.ts", "viewed")])
    );
    assert_eq!(viewed(&service, &other).await, json!([]));
}

// PullRequestService.test.ts:5053
#[tokio::test]
async fn keeps_environment_marks_apart_from_another_change_requests() {
    let service = environment_viewed_service(&Head::of(&[("src/a.ts", "blob-a")]));
    let press = presses(&gitlab_ref(), &[("src/a.ts", true)]);
    service.set_files_viewed(&press).await.unwrap();
    let other = with(&gitlab_ref(), json!({ "number": 2 }));
    assert_eq!(viewed(&service, &other).await, json!([]));
}

// PullRequestService.test.ts:5084
#[tokio::test]
async fn keeps_one_readers_marks_on_a_host_that_names_nobody() {
    let head = Head::of(&[("src/a.ts", "blob-a")]);
    let provider =
        environment_viewed_provider("gitlab", &head).answers(ProviderMethod::GetViewer, json!(""));
    let service = setup([on_gitlab()], [provider]).build();
    let press = presses(&gitlab_ref(), &[("src/a.ts", true)]);
    service.set_files_viewed(&press).await.unwrap();
    assert_eq!(
        viewed(&service, &gitlab_ref()).await,
        states(&[("src/a.ts", "viewed")])
    );
}

// PullRequestService.test.ts:5102
#[tokio::test]
async fn carries_a_bounded_number_of_its_own_marks_and_says_it_held_more() {
    let paths: Vec<String> = (0..MAX_FILES_VIEWED_ROWS + 40)
        .map(|at| format!("src/f{at:04}.ts"))
        .collect();
    let revisions: Vec<(&str, &str)> = paths.iter().map(|path| (path.as_str(), "blob")).collect();
    let service = environment_viewed_service(&Head::of(&revisions));
    let files: Vec<(&str, bool)> = paths.iter().map(|path| (path.as_str(), true)).collect();
    service
        .set_files_viewed(&presses(&gitlab_ref(), &files))
        .await
        .unwrap();
    let read = service.files_viewed(&gitlab_ref()).await.unwrap();
    assert_eq!(
        read["files"].as_array().unwrap().len(),
        MAX_FILES_VIEWED_ROWS
    );
    assert_eq!(read["truncated"], true);
}

// PullRequestService.test.ts:5125
#[tokio::test]
async fn keeps_azure_continuation_cursors_separate_for_repositories_with_the_same_name() {
    let seen = Held::list();
    let read = seen.clone();
    let mut provider =
        fake("azure-devops").says(ProviderMethod::ListChangeRequests, move |input| {
            read.push(input["cwd"].clone());
            page(&[change_request(7, JULY_2)], true, true)
        });
    provider.keyed_by_canonical_key = true;
    let checkout = |id: &str| {
        let repository = format!("{id}/project/_git/web");
        let root = format!("/{id}");
        hosted(id, id, &root, &repository, "azure-devops", "dev.azure.com")
    };
    let service = setup([checkout("org-a"), checkout("org-b")], [provider]).build();
    let first = service.list(&json!({ "state": "open" })).await.unwrap();
    let cursors = first["nextCursors"].as_object().unwrap();
    assert_eq!(cursors.len(), 2);
    let (key, cursor) = cursors
        .iter()
        .find(|(key, _)| key.contains("org-b"))
        .unwrap();
    seen.set(Vec::new());
    let mut next = json!({ "state": "open", "cursors": {} });
    next["cursors"][key] = cursor.clone();
    service.list(&next).await.unwrap();
    assert_eq!(seen.get(), [json!("/org-b")]);
}

// PullRequestService.test.ts:5163
#[tokio::test]
async fn pauses_uncached_activity_on_a_host_after_one_activity_read_is_rate_limited() {
    let reads = Held::count();
    let counted = reads.clone();
    let service = setup(
        [hosted(
            "p1",
            "web",
            "/repo",
            "acme/web",
            "gitlab",
            "gitlab.example.test",
        )],
        [
            fake("gitlab").tries(ProviderMethod::GetChangeRequestActivity, move |_| {
                counted.add();
                Err(provider_error(
                    "gitlab",
                    "getChangeRequestActivity",
                    "rate-limited",
                    "API rate limit exceeded.",
                ))
            }),
        ],
    )
    .build();
    let first = service.activity(&web_ref()).await.unwrap_err();
    assert_eq!(first["_tag"], OPERATION_ERROR);
    assert_eq!(first["cause"]["_tag"], "PullRequestProviderError");
    assert_eq!(first["cause"]["reason"], "rate-limited");
    assert_eq!(reads.get(), 1);

    // A different change request cannot reuse the first request's cached failure.
    let other = with(&web_ref(), json!({ "number": 2 }));
    let second = service.activity(&other).await.unwrap_err();
    assert_eq!(second["_tag"], OPERATION_ERROR);
    assert_eq!(second["cause"]["_tag"], "PullRequestProviderError");
    assert_eq!(second["cause"]["reason"], "rate-limited");
    // The Rust provider error keeps its cause as text: that of `SourceControlRateLimitPausedError`.
    let paused = second["cause"]["cause"].as_str().unwrap();
    assert!(paused.contains("gitlab.example.test"), "{paused}");
    assert_eq!(reads.get(), 1);
}

fn contents(changed: &str, old_path: &str, new_path: &str) -> Value {
    json!({ "changeType": changed, "oldPath": old_path, "newPath": new_path })
}

/// Answers every file's contents, noting `old->new`.
fn expanding(provider: Fake, read: &Held<Vec<String>>) -> Fake {
    let read = read.clone();
    provider.says(ProviderMethod::GetDiffFileContents, move |input| {
        let field = |key: &str| input[key].as_str().unwrap().to_owned();
        read.push(format!("{}->{}", field("oldPath"), field("newPath")));
        json!({ "oldContents": "old", "newContents": "new" })
    })
}

// PullRequestService.test.ts:5224
#[tokio::test]
async fn authorizes_cold_source_reads_with_paginated_paths_without_fetching_patch_hunks() {
    let (pages, read) = (Held::list(), Held::list());
    let paged = pages.clone();
    let provider = expanding(fake("github"), &read)
        .says(ProviderMethod::GetDiff, |_| {
            panic!("Membership must not fetch patch hunks")
        })
        .says(ProviderMethod::GetDiffFilePaths, move |input| {
            paged.push(input.get("cursor").cloned());
            if input.get("cursor").is_none() {
                json!({
                    "files": [{ "oldPath": "before.ts", "newPath": "after.ts" }],
                    "nextCursor": "next",
                })
            } else {
                json!({
                    "files": [{ "oldPath": "gone.ts", "newPath": "gone.ts" }],
                    "nextCursor": null,
                })
            }
        });
    let service = setup([project_a()], [provider]).build();
    for file in [
        contents("rename-changed", "before.ts", "after.ts"),
        contents("deleted", "gone.ts", "gone.ts"),
    ] {
        service
            .diff_file_contents(&with(&web_ref(), file))
            .await
            .unwrap();
    }
    for (old_path, new_path) in [
        (".env", ".env"),
        ("../after.ts", "../after.ts"),
        ("secret.ts", "after.ts"),
    ] {
        let input = with(&web_ref(), contents("change", old_path, new_path));
        let error = service.diff_file_contents(&input).await.unwrap_err();
        assert_eq!(error["reason"], "not-found");
    }
    assert_eq!(pages.get(), [None, Some(json!("next"))]);
    assert_eq!(read.get(), ["before.ts->after.ts", "gone.ts->gone.ts"]);
}

/// `activityListing`.
fn listing_commits(provider: Fake, oids: &[&str]) -> Fake {
    let commits: Vec<Value> = oids
        .iter()
        .map(|oid| {
            json!({
                "oid": oid,
                "messageHeadline": "Change",
                "committedDate": "2026-01-01T00:00:00.000Z",
            })
        })
        .collect();
    let activity = with(&empty_activity(), json!({ "commits": commits }));
    provider.answers(ProviderMethod::GetChangeRequestActivity, activity)
}

// PullRequestService.test.ts:5291
#[tokio::test]
async fn reads_a_commits_diff_only_for_a_commit_the_change_request_lists() {
    let listed = "a".repeat(40);
    let read = Held::list();
    let (diffed, expanded) = (read.clone(), read.clone());
    let service = setup(
        [project_a()],
        [listing_commits(fake("github"), &[&listed, &"b".repeat(40)])
            .says(ProviderMethod::GetDiff, move |input| {
                diffed.push(input["commit"].clone());
                slice(
                    "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n+x\n",
                    Value::Null,
                )
            })
            .says(ProviderMethod::GetDiffFileContents, move |input| {
                expanded.push(input["commit"].clone());
                json!({ "oldContents": "old", "newContents": "new" })
            })],
    )
    .build();
    let file = |commit: &str| {
        let input = with(&web_ref(), contents("change", "a.ts", "a.ts"));
        with(&input, json!({ "commit": commit }))
    };
    let whole = |commit: &str| with(&web_ref(), json!({ "commit": commit }));
    for commit in [
        "c".repeat(40),
        "abcdef".to_owned(),
        "A".repeat(41),
        String::new(),
    ] {
        let diff = service.diff(&whole(&commit)).await.unwrap_err();
        let contents = service.diff_file_contents(&file(&commit)).await;
        assert_eq!(diff["reason"], "not-found");
        assert_eq!(contents.unwrap_err()["reason"], "not-found");
    }
    assert!(read.get().is_empty());

    service.diff(&whole("AAAAAAA")).await.unwrap();
    service.diff_file_contents(&file("aaaaaaa")).await.unwrap();
    assert_eq!(read.get(), [json!(listed), json!(listed)]);
}

fn routed() -> Value {
    with(
        &web_ref(),
        json!({ "host": "github.com", "expectedAccountId": "101" }),
    )
}

fn private_file(reference: &Value) -> Value {
    with(reference, contents("change", "private.ts", "private.ts"))
}

fn private_patch() -> String {
    let added = "x".repeat(300_000);
    format!("diff --git a/private.ts b/private.ts\n--- a/private.ts\n+++ b/private.ts\n+{added}\n")
}

async fn keeps_cold_membership_in_its_scope(boundary: &'static str) {
    let commit = "a".repeat(40);
    let (started, release) = (Gate::new(), Gate::new());
    let credential = Held::new("broad");
    let path_reads = Held::count();
    let read = Held::list();
    let (starts, released, counted) = (started.clone(), release.clone(), path_reads.clone());
    let verified = credential.clone();
    let provider = expanding(listing_commits(fake("github"), &[&commit]), &read)
        .verifies(move || Ok(identity("101", "octocat", verified.get())))
        .says(ProviderMethod::GetDiff, |_| {
            panic!("Membership must not fetch patch hunks")
        })
        .runs(ProviderMethod::GetDiffFilePaths, move |input| {
            let (starts, released) = (starts.clone(), released.clone());
            let first = counted.add() == 1;
            async move {
                assert_eq!(input["cwd"], "/a");
                assert_eq!(input["host"], "github.com");
                assert_eq!(input["repository"], "acme/web");
                if !first {
                    return Ok(json!({ "files": [], "nextCursor": null }));
                }
                let pinned = (boundary == "commit").then(|| json!("a".repeat(40)));
                assert_eq!(input.get("commit").cloned(), pinned);
                starts.open();
                released.wait().await;
                Ok(json!({
                    "files": [{ "oldPath": "private.ts", "newPath": "private.ts" }],
                    "nextCursor": null,
                }))
            }
        });
    let service = setup([project_a()], [provider]).build();
    let input = private_file(&routed());
    let initial = if boundary == "commit" {
        with(&input, json!({ "commit": commit }))
    } else {
        input.clone()
    };
    let reader = (*service).clone();
    let loading = tokio::spawn(async move {
        let read = reader.diff_file_contents(&initial);
        reader.with_routing_credential(&initial, read).await
    });
    started.wait().await;
    match boundary {
        "expiry" => service.clock.advance(61_000).await,
        "refresh" => invalidate(&service, &input).await,
        _ => {}
    }
    release.open();
    loading.await.unwrap().unwrap();
    if boundary == "credential" {
        credential.set("restricted");
    }
    let error = service
        .with_routing_credential(&input, service.diff_file_contents(&input))
        .await
        .unwrap_err();
    assert_eq!(error["reason"], "not-found");
    assert_eq!(path_reads.get(), 2);
    assert_eq!(read.get().len(), 1);
}

// PullRequestService.test.ts:5336, commit
#[tokio::test]
async fn keeps_cold_metadata_membership_in_its_original_scope_through_an_in_flight_commit() {
    keeps_cold_membership_in_its_scope("commit").await;
}

// PullRequestService.test.ts:5336, credential
#[tokio::test]
async fn keeps_cold_metadata_membership_in_its_original_scope_through_an_in_flight_credential() {
    keeps_cold_membership_in_its_scope("credential").await;
}

// PullRequestService.test.ts:5336, expiry
#[tokio::test]
async fn keeps_cold_metadata_membership_in_its_original_scope_through_an_in_flight_expiry() {
    keeps_cold_membership_in_its_scope("expiry").await;
}

// PullRequestService.test.ts:5336, refresh
#[tokio::test]
async fn keeps_cold_metadata_membership_in_its_original_scope_through_an_in_flight_refresh() {
    keeps_cold_membership_in_its_scope("refresh").await;
}

// PullRequestService.test.ts:5411
#[tokio::test]
async fn reuses_loaded_oversized_diff_slices_to_expand_only_files_the_change_request_changes() {
    let (read, diffs) = (Held::list(), Held::list());
    let diffed = diffs.clone();
    let filler = "x".repeat(300_000);
    let renamed = format!(
        "diff --git a/src/old.ts b/src/new.ts\nrename from src/old.ts\nrename to src/new.ts\n--- a/src/old.ts\n+++ b/src/new.ts\n+{filler}\n"
    );
    let deleted = format!(
        "diff --git a/gone.md b/gone.md\ndeleted file mode 100644\n--- a/gone.md\n+++ /dev/null\n-{filler}\n"
    );
    let provider = expanding(fake("github"), &read).says(ProviderMethod::GetDiff, move |input| {
        diffed.push(input.get("cursor").cloned());
        if input.get("cursor").is_none() {
            slice(&renamed, json!("2"))
        } else {
            slice(&deleted, Value::Null)
        }
    });
    let service = setup(
        [github("p1", "t3code", "/a", "pingdotgg/t3code")],
        [provider],
    )
    .build();
    let wanted = with(&web_ref(), json!({ "repository": "pingdotgg/t3code" }));
    service.diff(&wanted).await.unwrap();
    let second = with(&wanted, json!({ "cursor": "2" }));
    service.diff(&second).await.unwrap();
    for file in [
        contents("rename-changed", "src/old.ts", "src/new.ts"),
        contents("deleted", "gone.md", "gone.md"),
    ] {
        service
            .diff_file_contents(&with(&wanted, file))
            .await
            .unwrap();
    }
    for file in [
        contents("deleted", ".env", ".env"),
        contents("change", "src/secret.ts", "src/new.ts"),
    ] {
        let refused = service.diff_file_contents(&with(&wanted, file)).await;
        assert_eq!(tag(refused), OPERATION_ERROR);
    }
    assert_eq!(read.get(), ["src/old.ts->src/new.ts", "gone.md->gone.md"]);
    assert_eq!(diffs.get(), [None, Some(json!("2"))]);
}

async fn does_not_reuse_loaded_membership(boundary: &str) {
    let commit = "a".repeat(40);
    let credential = Held::new("broad");
    let diffs = Held::count();
    let read = Held::list();
    let (verified, counted) = (credential.clone(), diffs.clone());
    let provider = expanding(listing_commits(fake("github"), &[&commit]), &read)
        .verifies(move || Ok(identity("101", "octocat", verified.get())))
        .says(ProviderMethod::GetDiff, move |_| {
            let first = counted.add() == 1;
            let patch = if first {
                private_patch()
            } else {
                String::new()
            };
            slice(&patch, Value::Null)
        });
    let service = setup([project_a()], [provider]).build();
    // Load at a commit and expand without one so the commit must be part of the membership key.
    let loaded = if boundary == "commit" {
        with(&routed(), json!({ "commit": commit }))
    } else {
        routed()
    };
    service
        .with_routing_credential(&loaded, service.diff(&loaded))
        .await
        .unwrap();
    if boundary == "credential" {
        credential.set("restricted");
    }
    let input = private_file(&routed());
    let error = service
        .with_routing_credential(&input, service.diff_file_contents(&input))
        .await
        .unwrap_err();
    assert_eq!(error["_tag"], OPERATION_ERROR);
    assert_eq!(error["reason"], "not-found");
    assert_eq!(diffs.get(), 2);
    assert!(read.get().is_empty());
}

// PullRequestService.test.ts:5503, commit
#[tokio::test]
async fn does_not_reuse_loaded_diff_membership_after_changing_commit() {
    does_not_reuse_loaded_membership("commit").await;
}

// PullRequestService.test.ts:5503, credential
#[tokio::test]
async fn does_not_reuse_loaded_diff_membership_after_changing_credential() {
    does_not_reuse_loaded_membership("credential").await;
}

async fn keeps_loaded_membership_in_its_scope(boundary: &str) {
    let commit = "a".repeat(40);
    let at_commit = boundary.contains("commit");
    let (started, release) = (Gate::new(), Gate::new());
    let diffs = Held::count();
    let (starts, released, counted) = (started.clone(), release.clone(), diffs.clone());
    let provider = expanding(listing_commits(fake("github"), &[&commit]), &Held::list()).runs(
        ProviderMethod::GetDiff,
        move |_| {
            let (starts, released) = (starts.clone(), released.clone());
            let first = counted.add() == 1;
            async move {
                if !first {
                    return Ok(slice("", Value::Null));
                }
                starts.open();
                released.wait().await;
                Ok(slice(&private_patch(), Value::Null))
            }
        },
    );
    let service = setup([project_a()], [provider]).build();
    let wanted = if at_commit {
        with(&web_ref(), json!({ "commit": commit }))
    } else {
        web_ref()
    };
    let (reader, input) = ((*service).clone(), wanted.clone());
    let loading = tokio::spawn(async move { reader.diff(&input).await });
    started.wait().await;
    match boundary {
        "expiry" => service.clock.advance(61_000).await,
        "commit expiry" => service.clock.advance(11 * 60_000).await,
        "cache hit" | "commit cache hit" => service.clock.advance(30_000).await,
        _ => invalidate(&service, &wanted).await,
    }
    release.open();
    loading.await.unwrap().unwrap();
    let file = private_file(&wanted);
    if boundary.contains("cache hit") {
        service.diff(&wanted).await.unwrap();
        service.diff(&wanted).await.unwrap();
        let (held, expired) = if at_commit {
            (9 * 60_000, 60_000)
        } else {
            (29_000, 2_000)
        };
        service.clock.advance(held).await;
        assert_eq!(
            service.diff_file_contents(&file).await.unwrap(),
            json!({ "oldContents": "old", "newContents": "new" })
        );
        assert_eq!(diffs.get(), 1);
        service.clock.advance(expired).await;
    }
    let error = service.diff_file_contents(&file).await.unwrap_err();
    assert_eq!(error["_tag"], OPERATION_ERROR);
    assert_eq!(error["reason"], "not-found");
    assert_eq!(diffs.get(), 2);
}

// PullRequestService.test.ts:5565, expiry
#[tokio::test]
async fn keeps_a_loaded_diffs_original_membership_scope_through_an_in_flight_expiry() {
    keeps_loaded_membership_in_its_scope("expiry").await;
}

// PullRequestService.test.ts:5565, commit expiry
#[tokio::test]
async fn keeps_a_loaded_diffs_original_membership_scope_through_an_in_flight_commit_expiry() {
    keeps_loaded_membership_in_its_scope("commit expiry").await;
}

// PullRequestService.test.ts:5565, cache hit
#[tokio::test]
async fn keeps_a_loaded_diffs_original_membership_scope_through_an_in_flight_cache_hit() {
    keeps_loaded_membership_in_its_scope("cache hit").await;
}

// PullRequestService.test.ts:5565, commit cache hit
#[tokio::test]
async fn keeps_a_loaded_diffs_original_membership_scope_through_an_in_flight_commit_cache_hit() {
    keeps_loaded_membership_in_its_scope("commit cache hit").await;
}

// PullRequestService.test.ts:5565, refresh
#[tokio::test]
async fn keeps_a_loaded_diffs_original_membership_scope_through_an_in_flight_refresh() {
    keeps_loaded_membership_in_its_scope("refresh").await;
}
