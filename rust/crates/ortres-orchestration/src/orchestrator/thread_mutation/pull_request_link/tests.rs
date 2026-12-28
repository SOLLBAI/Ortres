#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::{list, spread, text};
use crate::orchestrator::world::{PROJECT, World, create, on};

fn command(thread: &str, command_type: &str, id: &str, fields: Value) -> Value {
    spread(&on(thread, command_type, fields), json!({"commandId": id}))
}

fn link(thread: &str, id: &str, repository: &str, number: u64, source: &str) -> Value {
    let url = format!(
        "https://github.com/{}/pull/{number}",
        repository.to_lowercase()
    );
    let fields = json!({
        "host": "GitHub.com",
        "repository": repository,
        "number": number,
        "url": url,
        "source": source,
    });
    command(thread, "thread.pull-request.link", id, fields)
}

fn unlink(thread: &str, id: &str, number: u64) -> Value {
    let fields = json!({"host": "github.com", "repository": "pingdotgg/t3code", "number": number});
    command(thread, "thread.pull-request.unlink", id, fields)
}

async fn links(world: &World, thread: &str) -> Vec<Value> {
    let shell = world.shell(thread).await.unwrap();
    list(&shell, "pullRequests").to_vec()
}

async fn numbers(world: &World, thread: &str) -> Vec<u64> {
    let links = links(world, thread).await;
    links
        .iter()
        .filter_map(|link| link["number"].as_u64())
        .collect()
}

/// A thread on a branch whose pull request the discovery found.
async fn discovered(world: &World, thread: &str) {
    let branch = json!({"branch": "feature/pr-links"});
    world.dispatch(&create(thread, branch)).await.unwrap();
    let discover = json!({
        "projectId": PROJECT,
        "snapshotSequence": world.sequence(thread).await,
        "expected": {
            "workspaceRoot": "/work/p",
            "branch": "feature/pr-links",
            "worktreePath": null,
            "linkedPullRequest": null,
            "branchPullRequest": null,
        },
        "branchPullRequest": {
            "projectId": PROJECT,
            "repository": "pingdotgg/t3code",
            "number": 1,
            "url": "https://github.com/pingdotgg/t3code/pull/1",
        },
    });
    let sync = command(
        thread,
        "thread.pull-request.sync",
        &format!("{thread}:discover"),
        discover,
    );
    world.dispatch(&sync).await.unwrap();
}

/// "keeps the branch pull request when linking another pull request".
#[tokio::test]
async fn keeps_the_branch_pull_request_when_linking_another() {
    let world = World::new().await;
    discovered(&world, "a").await;
    for (index, number) in [2, 2, 1, 3].into_iter().enumerate() {
        let id = format!("link-{index}");
        let link = link("a", &id, "Pingdotgg/T3code", number, "manual");
        world.dispatch(&link).await.unwrap();
        let expected: &[u64] = if number == 3 { &[1, 2, 3] } else { &[1, 2] };
        assert_eq!(numbers(&world, "a").await, expected);
    }
    world.dispatch(&unlink("a", "unlink", 1)).await.unwrap();
    let after = link("a", "after-unlink", "pingdotgg/t3code", 4, "manual");
    world.dispatch(&after).await.unwrap();
    world.rebuild().await;
    assert_eq!(numbers(&world, "a").await, [2, 3, 4]);

    for (index, route) in ["pull", "pulls"].into_iter().enumerate() {
        let number = 21353 + index;
        let fields = json!({
            "host": "git.cafe",
            "repository": "pingdotgg/t3code",
            "number": number,
            "url": format!("https://git.cafe/pingdotgg/t3code/{route}/{number}"),
            "source": "manual",
        });
        let id = format!("gitcafe-{index}");
        let link = command("a", "thread.pull-request.link", &id, fields);
        world.dispatch(&link).await.unwrap();
    }
    world.rebuild().await;
    let links = links(&world, "a").await;
    let urls: Vec<&str> = links
        .iter()
        .filter(|link| link["host"] == "git.cafe")
        .filter_map(|link| text(link, "url"))
        .collect();
    assert_eq!(
        urls,
        [
            "https://git.cafe/pingdotgg/t3code/pulls/21353",
            "https://git.cafe/pingdotgg/t3code/pulls/21354",
        ]
    );
}

/// "keeps the branch pull request beside one opened in another repository".
#[tokio::test]
async fn keeps_the_branch_pull_request_beside_one_of_another_repository() {
    let world = World::new().await;
    for (thread, repository, number, expected) in [
        (
            "other",
            "pingdotgg/api",
            7,
            vec!["pingdotgg/t3code#1", "pingdotgg/api#7"],
        ),
        // A branch that moved on to a new pull request does not drag the old one along.
        ("same", "pingdotgg/t3code", 2, vec!["pingdotgg/t3code#2"]),
    ] {
        discovered(&world, thread).await;
        let id = format!("{thread}:link");
        let link = link(thread, &id, repository, number, "created");
        world.dispatch(&link).await.unwrap();
        let shown: Vec<String> = links(&world, thread)
            .await
            .iter()
            .map(|link| format!("{}#{}", text(link, "repository").unwrap(), link["number"]))
            .collect();
        assert_eq!(shown, expected);
    }
}

/// "retains multiple pull requests and dismissed stack members through rebuilds".
#[tokio::test]
async fn keeps_a_dismissed_stack_member_until_the_user_links_it_again() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    for (number, source) in [(1, "manual"), (2, "stack")] {
        let id = format!("link-{number}");
        let link = link("a", &id, "Pingdotgg/T3code", number, source);
        world.dispatch(&link).await.unwrap();
    }
    let keys: Vec<Value> = links(&world, "a")
        .await
        .iter()
        .map(|link| json!([link["host"], link["repository"], link["number"]]))
        .collect();
    assert_eq!(
        keys,
        [
            json!(["github.com", "pingdotgg/t3code", 1]),
            json!(["github.com", "pingdotgg/t3code", 2]),
        ]
    );

    world.dispatch(&unlink("a", "dismiss", 2)).await.unwrap();
    world.dispatch(&unlink("a", "unlink", 1)).await.unwrap();
    let shown: Vec<Value> = links(&world, "a")
        .await
        .iter()
        .map(|link| json!([link["number"], link["source"]]))
        .collect();
    assert_eq!(shown, [json!([2, "stack-dismissed"])]);

    let found = link("a", "rediscover", "Pingdotgg/T3code", 2, "stack");
    world.dispatch(&found).await.unwrap();
    assert_eq!(links(&world, "a").await[0]["source"], "stack-dismissed");
    world.rebuild().await;
    assert_eq!(links(&world, "a").await[0]["source"], "stack-dismissed");

    let restored = link("a", "restore", "Pingdotgg/T3code", 2, "manual");
    world.dispatch(&restored).await.unwrap();
    assert_eq!(links(&world, "a").await[0]["source"], "manual");
}
