//! What the reactor does after an agent's shell command, and when its run ends.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::fixture::{
    Harness, NOW, Options, answers, command_printed, command_ran, each, make_thread,
    merging_threads, run_updated, sorted_numbers, summary_in, synced_link, with,
};
use crate::orchestrator::helpers::spread;
use crate::provider_session_manager::test_fixture::clock::settle;

/// `[number, snapshot.state]` of each command.
fn synced_states(commands: &[Value]) -> Vec<(Value, Value)> {
    let states = commands.iter().map(|command| {
        let state = command["snapshot"]["state"].clone();
        (command["number"].clone(), state)
    });
    states.collect()
}

/// A summary whose state the case changes.
fn changing(threads: Vec<Value>, state: &Arc<Mutex<&'static str>>) -> Options {
    let state = Arc::clone(state);
    Options {
        summary: answers(move |input| Ok(summary_in(input, *state.lock().unwrap()))),
        ..with(threads)
    }
}

#[tokio::test]
async fn reads_open_links_fresh_only_for_a_thread_that_ran_a_merge_command() {
    for merge_command in [
        "gh pr merge 7 --squash 2>&1 | tail -3",
        "cafe pr merge 7 --squash",
        "az repos pr update --id 7 --status completed",
    ] {
        let state = Arc::new(Mutex::new("open"));
        let threads = vec![
            make_thread("agent", vec![synced_link(7, json!({}))]),
            make_thread("other", vec![synced_link(9, json!({}))]),
        ];
        let harness = Harness::started(changing(threads, &state)).await;
        let world = &harness.world;
        *state.lock().unwrap() = "merged";
        world.summary_calls.lock().unwrap().clear();
        world.publish(command_ran("other", "gh pr view 9", "command"));
        world.publish(run_updated("other", "completed"));
        world.publish(command_ran("agent", merge_command, "command"));
        world.publish(run_updated("agent", "completed"));
        harness.next_reaction().await;
        assert_eq!(world.invalidated_numbers(), [7], "{merge_command}");
        assert_eq!(sorted_numbers(&world.summaries()), [7], "{merge_command}");
        let merged = [(json!(7), json!("merged"))];
        assert_eq!(synced_states(&world.synced()), merged, "{merge_command}");
    }
}

#[tokio::test]
async fn reopens_a_watchs_checks_when_its_threads_agent_pushes() {
    let watch = json!({
        "startedAt": NOW,
        "headSha": "aaaaaaaaaa",
        "failedChecks": [],
        "passed": true,
        "passedChecks": ["test"],
        "remarksThrough": NOW,
        "remarkIds": [],
        "conflicting": false,
        "wakes": 0,
    });
    let answered = spread(&watch, json!({ "checksPending": false }));
    let watched = |number: u64, watch: Value| {
        vec![spread(
            &synced_link(number, json!({})),
            json!({ "watch": watch }),
        )]
    };
    let harness = Harness::started(with(vec![
        make_thread("agent", watched(7, answered)),
        make_thread("unread", watched(8, watch)),
    ]))
    .await;
    let world = &harness.world;
    let status = "git status && echo 'then git push'";
    let push = "cd app && git -C . push --force-with-lease";
    let stack = r#"/bin/zsh -lc "gh stack submit --auto""#;
    world.publish(command_ran("agent", status, "status"));
    // A watch that has not read its checks yet has no answer to forget.
    world.publish(command_ran("unread", "git push", "unread-push"));
    world.publish(command_ran("agent", push, "push"));
    world.publish(command_ran("agent", stack, "stack"));
    for item in ["push", "stack"] {
        let command = world.reopen_commands.take().await;
        assert_eq!(command["threadId"], "agent");
        let id = format!("server:pr-push-checks:agent:item:agent:{item}");
        assert_eq!(command["commandId"], id);
    }
}

#[tokio::test]
async fn reads_open_links_again_when_the_run_ends_after_merge_auto_left_them_open() {
    let state = Arc::new(Mutex::new("open"));
    let threads = vec![make_thread("agent", vec![synced_link(7, json!({}))])];
    let harness = Harness::started(changing(threads, &state)).await;
    let world = &harness.world;
    world.publish(command_ran("agent", "gh pr merge 7 --auto", "command"));
    harness.next_reaction().await;
    *state.lock().unwrap() = "merged";
    world.sync_commands.lock().unwrap().clear();
    world.publish(run_updated("agent", "completed"));
    harness.next_reaction().await;
    let merged = [(json!(7), json!("merged"))];
    assert_eq!(synced_states(&world.synced()), merged);
}

#[tokio::test]
async fn reads_links_fresh_as_soon_as_a_merge_command_ends_before_its_run_ends() {
    for (initial, closed_at) in [
        ("open", Value::Null),
        ("closed", json!("2026-08-20T00:00:00.000Z")),
    ] {
        let snapshot = json!({ "state": initial, "closedAt": closed_at });
        let threads = vec![make_thread("agent", vec![synced_link(7, snapshot.clone())])];
        let state = Arc::new(Mutex::new(initial));
        let current = Arc::clone(&state);
        let harness = Harness::started(Options {
            summary: answers(move |input| {
                let summary = summary_in(input, *current.lock().unwrap());
                let is_initial = summary["state"] == initial;
                let snapshot = if is_initial {
                    snapshot.clone()
                } else {
                    json!({})
                };
                Ok(spread(&summary, snapshot))
            }),
            ..with(threads)
        })
        .await;
        let world = &harness.world;
        *state.lock().unwrap() = "merged";
        world.publish(command_ran("agent", "gh pr merge 7", "command"));
        harness.next_reaction().await;
        let merged = [(json!(7), json!("merged"))];
        assert_eq!(synced_states(&world.synced()), merged, "{initial}");
    }
}

/// Not in the TypeScript cases: a restart or a re-projection can store the same item twice.
#[tokio::test]
async fn reads_open_links_once_for_a_merge_command_that_settles_twice() {
    let threads = vec![make_thread("agent", vec![synced_link(7, json!({}))])];
    let harness = Harness::started(with(threads)).await;
    let world = &harness.world;
    for _ in 0..2 {
        world.publish(command_ran("agent", "gh pr merge 7", "merge"));
    }
    harness.next_reaction().await;
    settle().await;
    harness.reactor.drain().await;
    assert_eq!(world.invalidated_numbers(), [7]);
    assert!(world.snapshot_reads.take_all().is_empty());
    // The run's end asks once more, whatever the command answered.
    world.publish(run_updated("agent", "completed"));
    world.publish(run_updated("agent", "completed"));
    harness.next_reaction().await;
    settle().await;
    harness.reactor.drain().await;
    assert_eq!(world.invalidated_numbers(), [7, 7]);
    assert!(world.snapshot_reads.take_all().is_empty());
}

const PULL_120: &str = "https://github.com/owner/repository/pull/120";
const PULL_124: &str = "https://github.com/owner/repository/pull/124";
const PULLS_120_124: &str =
    "https://github.com/owner/repository/pull/120\nhttps://github.com/owner/repository/pull/124";

/// `[name, input, output, linked]`.
const CREATED: [(&str, &str, &str, &[u64]); 26] = [
    (
        "a plain create",
        r#"gh pr create --base main --head feature --title "fix: 7 things" --body-file /tmp/body.md"#,
        "https://github.com/owner/repository/pull/124\n",
        &[124],
    ),
    (
        "a Codex shell wrapper after a push",
        r#"/bin/zsh -lc "git push -u origin feature 2>&1 | tail -2 && gh pr create --fill""#,
        "remote: Create a pull request for 'feature' on GitHub by visiting:\nremote:      https://github.com/owner/repository/pull/new/feature\nhttps://github.com/owner/repository/pull/124",
        &[124],
    ),
    (
        "a Codex script quoted in pieces around a heredoc",
        "/bin/zsh -lc \"cat > /tmp/body.md <<'EOF'\nSet the \"'`hidden`'\" flag.\nEOF\ngh pr create --fill --body-file /tmp/body.md\"",
        "https://github.com/owner/repository/pull/62\n",
        &[62],
    ),
    (
        "an older pull request read in the same command",
        "gh pr view 120 --json url --jq .url && gh pr create --fill",
        PULLS_120_124,
        &[124],
    ),
    (
        "both layers of a stack",
        "gh pr create --base main --head a --fill && gh pr create --base a --head b --fill",
        "https://github.com/owner/repository/pull/124\nhttps://github.com/owner/repository/pull/125",
        &[124, 125],
    ),
    (
        "the first pull request of a new repository",
        "cargo test 2>&1 | tail -1 && timeout 60 gh pr create -R owner/repository --fill",
        "test result: ok\nhttps://github.com/owner/repository/pull/1",
        &[1],
    ),
    (
        "a GitLab merge request",
        "glab mr create --fill --yes",
        "!3 Fix the thing (feature)\n https://gitlab.com/owner/repository/-/merge_requests/3\n",
        &[3],
    ),
    (
        "a new pull request whose number appears in the create command",
        "timeout 60 gh pr create --fill",
        "https://github.com/owner/repository/pull/60",
        &[60],
    ),
    (
        "a create subcommand that does not end its shell word",
        "gh pr create#typo; gh pr view --json url --jq .url",
        PULL_124,
        &[],
    ),
    (
        "a create after an empty heredoc",
        "cat > /tmp/notes.md <<'EOF'\nEOF\ngh pr create --fill",
        PULL_124,
        &[124],
    ),
    (
        "a read with no create",
        "gh pr view 124 --json url --jq .url",
        PULL_124,
        &[],
    ),
    (
        "a create command quoted in another program's query",
        r#"sqlite3 audit.db "select output from items where input like '%gh pr create%'""#,
        PULL_124,
        &[],
    ),
    (
        "a create command with a separator inside quotes",
        "echo 'example: gh pr create; gh pr create --fill' && gh pr view --json url --jq .url",
        PULL_124,
        &[],
    ),
    (
        "more URLs than create commands",
        "gh pr view --json url --jq .url && gh pr create --fill",
        PULLS_120_124,
        &[],
    ),
    (
        "a create command only in heredoc text",
        "cat > notes.md <<'EOF'\nOpen it with gh pr create.\nEOF\ngh pr list --json url --jq '.[].url'",
        PULL_124,
        &[],
    ),
    (
        "a create command after a comment that starts at a separator",
        "gh pr view --json url --jq .url;# note; gh pr create --fill",
        PULL_124,
        &[],
    ),
    (
        "a create beside a command that lists other pull requests",
        "gh pr list --json url --jq '.[].url' && gh pr create --fill > /dev/null",
        PULL_120,
        &[],
    ),
    (
        "another host's URL beside a create command",
        "gh pr create --fill",
        "https://gitlab.com/owner/repository/-/merge_requests/3",
        &[],
    ),
    (
        "an existing pull request quoted in another command",
        "printf '%s\\n' 'https://github.com/owner/repository/pull/120'; gh pr create --fill > /dev/null",
        PULL_120,
        &[],
    ),
    (
        "a create that runs every command by its full path",
        "/opt/homebrew/bin/gh api user && /usr/bin/env /opt/homebrew/bin/gh pr create --fill",
        PULL_124,
        &[124],
    ),
    (
        "a token read by a command",
        "GH_TOKEN=$(gh auth token --user work) gh pr create --fill",
        PULL_124,
        &[124],
    ),
    (
        "a create that unsets a token for the command",
        "env -u GITHUB_TOKEN gh pr create --fill",
        PULL_124,
        &[124],
    ),
    (
        "a create after reading the signed-in user",
        "gh api user -q .login && gh pr create --fill",
        "octocat\nhttps://github.com/owner/repository/pull/124",
        &[124],
    ),
    (
        "a hidden create after printing the signed-in user's website",
        "gh api user --jq .blog && gh pr create --fill >/dev/null",
        PULL_124,
        &[],
    ),
    (
        "a hidden create after filtering a captured account response",
        "profile=$(\n  gh api user\n)\njq -r .blog <<< \"$profile\" && gh pr create --fill >/dev/null",
        PULL_124,
        &[],
    ),
    (
        "a create alongside a gh api endpoint under user",
        "gh api user/repos && gh pr create --fill",
        PULL_124,
        &[],
    ),
];

#[tokio::test]
async fn links_what_the_command_created() {
    for (name, input, output, linked) in CREATED {
        let harness = Harness::started(with(merging_threads())).await;
        let child = "delegated-child";
        let events = vec![command_printed(child, input, output)];
        let links = harness.links_from(events).await;
        let numbers: Vec<Value> = linked.iter().map(|number| json!(number)).collect();
        assert_eq!(each(&links, "number"), numbers, "{name}");
        for link in &links {
            assert_eq!(link["threadId"], child, "{name}");
            assert_eq!(link["source"], "created", "{name}");
        }
    }
}

#[tokio::test]
async fn links_a_created_pull_request_once_its_command_settles_with_one_command_id() {
    let harness = Harness::started(with(merging_threads())).await;
    let settled = command_printed("agent", "gh pr create --fill", PULL_124);
    let mut running = settled.clone();
    running["payload"]["status"] = json!("running");
    let links = harness
        .links_from(vec![running, settled.clone(), settled])
        .await;
    assert_eq!(each(&links, "number"), [124, 124]);
    let id = "server:pr-created-link:agent:item:agent:command:github.com/owner/repository#124";
    assert_eq!(each(&links, "commandId"), [id, id]);
    assert_eq!(links[0]["url"], PULL_124);
}

#[tokio::test]
async fn a_merge_while_no_reactor_ran_is_stored_once() {
    let state = Arc::new(Mutex::new("open"));
    let mut threads = vec![make_thread("agent", vec![synced_link(7, json!({}))])];
    let mut stored = Vec::new();
    for now in ["open", "merged", "merged"] {
        *state.lock().unwrap() = now;
        let harness = Harness::started(changing(threads, &state)).await;
        stored.push(synced_states(&harness.world.synced()));
        harness.world.apply_recorded_syncs();
        threads = harness.world.threads.lock().unwrap().clone();
    }
    assert_eq!(stored[1], [(json!(7), json!("merged"))]);
    assert!(stored[2].is_empty());
}
