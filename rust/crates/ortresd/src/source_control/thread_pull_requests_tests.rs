//! The cases of `packages/client-runtime/src/threadPullRequests.test.ts` for the functions the
//! server uses. That file's cases for the current pull request, the badge and search are not here.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

fn functions() -> ThreadPullRequests {
    thread_pull_requests().unwrap()
}

fn snapshot(head: &str, base: &str) -> Value {
    json!({
        "state": "open",
        "title": "Change",
        "headBranch": head,
        "baseBranch": base,
        "isDraft": false,
        "updatedAt": "2026-01-01T00:00:00.000Z",
        "syncedAt": "2026-01-01T00:00:00.000Z",
    })
}

fn link(number: u64) -> Value {
    json!({
        "host": "github.com",
        "repository": "pingdotgg/t3code",
        "number": number,
        "url": format!("https://github.com/pingdotgg/t3code/pull/{number}"),
        "source": "manual",
        "linkedAt": format!("2026-01-01T00:00:{number:02}.000Z"),
        "snapshot": null,
        "stack": null,
    })
}

fn on(number: u64, head: &str, base: &str) -> Value {
    with(link(number), "snapshot", snapshot(head, base))
}

fn with(mut link: Value, key: &str, value: Value) -> Value {
    link[key] = value;
    link
}

fn stack(id: &str, layers: &[u64]) -> Value {
    let layers: Vec<Value> = layers
        .iter()
        .map(|number| json!({ "number": number, "headBranch": format!("pr-{number}"), "state": "open" }))
        .collect();
    json!({
        "kind": "native",
        "id": id,
        "number": 1,
        "url": "https://github.com/pingdotgg/t3code/stacks/1",
        "base": "main",
        "layers": layers,
    })
}

fn chains(links: &[Value]) -> Vec<(ChainKind, Vec<u64>, Vec<usize>)> {
    functions()
        .resolve_thread_pull_request_chains(links)
        .into_iter()
        .map(|chain| {
            let numbers = chain.layers.iter().map(number_of).collect();
            (chain.kind, numbers, chain.depths)
        })
        .collect()
}

use ChainKind::{Derived, Native};

fn key(host: &str, repository: &str, number: u64) -> ThreadPullRequestKeySource {
    ThreadPullRequestKeySource {
        host: host.to_owned(),
        repository: repository.to_owned(),
        number,
        ..ThreadPullRequestKeySource::default()
    }
}

// threadPullRequests.test.ts:63
#[test]
fn recovers_forgejo_ports_from_old_stored_urls_and_keeps_separate_servers_distinct() {
    let functions = functions();
    let old = ThreadPullRequestKeySource {
        url: Some("http://forge.example:3000/team/repo/pulls/1".to_owned()),
        ..key("forge.example", "team/repo", 1)
    };
    let with_port = ThreadPullRequestKeySource {
        host: "forge.example:3000".to_owned(),
        ..old.clone()
    };
    assert!(functions.thread_pull_request_keys_equal(&old, &with_port));
    let bare = key("forge.example:3000", "team/repo", 1);
    assert!(functions.thread_pull_request_keys_equal(&old, &bare));
    let other_server = ThreadPullRequestKeySource {
        url: Some("http://forge.example:4000/team/repo/pulls/1".to_owned()),
        ..old.clone()
    };
    assert!(!functions.thread_pull_request_keys_equal(&old, &other_server));
}

// threadPullRequests.test.ts:85
#[test]
fn recovers_azure_repository_keys_from_stored_urls() {
    let functions = functions();
    let url = "https://dev.azure.com/org-a/project/_git/web/pullrequest/7";
    let linked = json!({ "repository": "web", "number": 7, "url": url });
    assert_eq!(
        functions.legacy_thread_pull_request_key(&linked, None),
        ThreadPullRequestKey {
            host: "dev.azure.com".to_owned(),
            repository: "org-a/project/_git/web".to_owned(),
            number: 7,
        }
    );
    let own = ThreadPullRequestKeySource {
        url: Some(url.to_owned()),
        ..key("dev.azure.com", "org-a/project/_git/web", 7)
    };
    let legacy_host = key(
        "org-a.visualstudio.com",
        "DefaultCollection/project/_git/web",
        7,
    );
    assert!(functions.thread_pull_request_keys_equal(&own, &legacy_host));
}

#[test]
fn a_legacy_link_no_host_reads_takes_the_fallback_or_its_urls_host() {
    let functions = functions();
    let host = |url: &str, fallback: Option<&str>| {
        let linked = json!({ "repository": " Team/Repo ", "number": 1, "url": url });
        let key = functions.legacy_thread_pull_request_key(&linked, fallback);
        assert_eq!((key.repository.as_str(), key.number), ("team/repo", 1));
        key.host
    };
    assert_eq!(host("https://Example.test/x", None), "example.test");
    assert_eq!(host("https://example.test/x", Some(" Forge ")), "forge");
    assert_eq!(host("https://example.test/x", Some(" ")), "unknown");
    assert_eq!(host("not a url", None), "unknown");
}

// threadPullRequests.test.ts:194
#[test]
fn chains_links_by_base_to_head_within_a_repository_bottom_to_top() {
    let links = [
        on(3, "c", "b"),
        on(1, "a", "main"),
        on(2, "b", "a"),
        on(9, "solo", "main"),
    ];
    assert_eq!(
        chains(&links),
        [
            (Derived, vec![1, 2, 3], vec![0, 1, 2]),
            (Derived, vec![9], vec![0]),
        ]
    );
}

// threadPullRequests.test.ts:207
#[test]
fn keeps_every_link_built_on_the_same_parent_under_it() {
    let links = [
        on(3, "c", "a"),
        on(5, "p", "main"),
        on(6, "q", "p"),
        on(1, "a", "p"),
        on(2, "b", "a"),
        on(9, "solo", "main"),
    ];
    assert_eq!(
        chains(&links),
        [
            (Derived, vec![5, 6, 1, 3, 2], vec![0, 1, 1, 2, 2]),
            (Derived, vec![9], vec![0]),
        ]
    );
}

// threadPullRequests.test.ts:250
#[test]
fn uses_a_later_complete_native_snapshot_for_layer_order() {
    let links = [18, 20, 83, 84].map(|number| {
        let layers: &[u64] = if number < 83 {
            &[79, 37, 38, 39, 76, 18, 20]
        } else {
            &[79, 37, 38, 39, 76, 18, 20, 83, 84]
        };
        with(on(number, "feature", "main"), "stack", stack("80", layers))
    });
    assert_eq!(
        chains(&links),
        [(Native, vec![18, 20, 83, 84], vec![0, 1, 2, 3])]
    );
}

// threadPullRequests.test.ts:282
#[test]
fn uses_the_earliest_longest_partial_snapshot_and_appends_missing_members_in_stored_order() {
    let layers: [&[u64]; 4] = [&[3, 2], &[9, 2, 3], &[9, 3, 2], &[9, 3, 2]];
    let links: Vec<Value> = layers
        .into_iter()
        .zip(1..)
        .map(|(layers, number)| with(link(number), "stack", stack("s1", layers)))
        .collect();
    assert_eq!(chains(&links)[0].1, [2, 3, 1, 4]);
    assert_eq!(chains(&links).len(), 1);
}

// threadPullRequests.test.ts:307
#[test]
fn uses_the_native_stack_order_when_the_host_provides_one() {
    let shared = stack("s1", &[5, 6]);
    let links = [
        with(on(6, "b", "main"), "stack", shared.clone()),
        with(on(5, "a", "main"), "stack", shared),
        link(8),
    ];
    assert_eq!(
        chains(&links),
        [
            (Native, vec![5, 6], vec![0, 1]),
            (Derived, vec![8], vec![0]),
        ]
    );
}

// threadPullRequests.test.ts:401
#[test]
fn keeps_branch_matching_case_sensitive_while_ignoring_repository_case() {
    let bottom = with(
        on(1, "Base", "main"),
        "repository",
        json!("PingDotGG/T3code"),
    );
    assert_eq!(chains(&[bottom.clone(), on(2, "top", "base")]).len(), 2);
    let top = on(2, "top", "Base");
    let found = functions().resolve_thread_pull_request_chains(&[bottom.clone(), top.clone()]);
    assert_eq!(found[0].layers, [bottom, top]);
}

// threadPullRequests.test.ts:416
#[test]
fn preserves_cyclic_links_without_presenting_a_guessed_stack_order() {
    assert_eq!(
        chains(&[on(1, "a", "b"), on(2, "b", "a")]),
        [(Derived, vec![1], vec![0]), (Derived, vec![2], vec![0])]
    );
}

// threadPullRequests.test.ts:435
#[test]
fn lists_a_pull_request_once_when_two_links_share_its_identity() {
    let links = [on(1, "a", "main"), on(1, "b", "a"), on(1, "c", "main")];
    let found = functions().resolve_thread_pull_request_chains(&links);
    let layers: Vec<&Vec<Value>> = found.iter().map(|chain| &chain.layers).collect();
    assert_eq!(layers, [&vec![links[0].clone()]]);
}

// threadPullRequests.test.ts:446
#[test]
fn does_not_guess_a_parent_when_a_head_branch_was_reused() {
    let links = [
        on(1, "reused", "main"),
        on(2, "reused", "main"),
        on(3, "top", "reused"),
    ];
    assert_eq!(
        chains(&links),
        [
            (Derived, vec![1], vec![0]),
            (Derived, vec![2], vec![0]),
            (Derived, vec![3], vec![0]),
        ]
    );
}

#[test]
fn hidden_members_are_in_no_chain() {
    let hidden = with(link(1), "source", json!("stack-dismissed"));
    let links = [hidden, link(2)];
    assert_eq!(visible_thread_pull_requests(&links), [link(2)]);
    assert_eq!(chains(&links), [(Derived, vec![2], vec![0])]);
}

#[test]
fn reads_and_updates_the_links_of_a_thread() {
    let functions = functions();
    let linked = json!({
        "projectId": "p",
        "repository": "pingdotgg/t3code",
        "number": 12,
        "url": "https://github.com/pingdotgg/t3code/pull/12",
    });
    let legacy = functions.thread_pull_requests_of(&json!({ "linkedPullRequest": linked }));
    let expected = with(link(12), "linkedAt", json!("1970-01-01T00:00:00.000Z"));
    assert_eq!(legacy, [expected]);
    for thread in [
        json!({}),
        json!({ "linkedPullRequest": null }),
        json!({ "pullRequests": [], "linkedPullRequest": linked }),
    ] {
        assert_eq!(functions.thread_pull_requests_of(&thread), [] as [Value; 0]);
    }

    let thread = json!({ "id": "t", "pullRequests": [link(1), link(2)] });
    let updated = with(on(2, "a", "main"), "repository", json!("PingDotGG/T3Code"));
    assert_eq!(
        functions.apply_thread_pull_request_link_update(&thread, &updated),
        json!({ "id": "t", "pullRequests": [link(1), updated] })
    );
}
