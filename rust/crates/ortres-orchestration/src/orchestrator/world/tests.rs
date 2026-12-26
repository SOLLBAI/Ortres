use std::sync::atomic::Ordering;

use serde_json::json;

use super::{World, WorldOptions};
use crate::orchestrator::closure::{REACHED, Reached, unported_system};
use crate::orchestrator::helpers::legacy_pull_request_link;
use crate::orchestrator::recorded::{Outcome, Sequence, Waits, replay, sequences};

/// The services that a pull request command and a checkpoint rollback take.
#[tokio::test]
async fn the_services_parse_pull_requests_and_judge_a_restore() {
    let world = World::new().await;
    let services = &world.orchestrator.orchestrator.services;
    let link = |url: &str| {
        let canonical_url = &services.canonicalize_git_cafe_pull_request_url;
        let hosts = services.change_request_hosts.as_ref();
        let linked = json!({"url": url, "repository": "A/b", "number": 3});
        legacy_pull_request_link(hosts, |url| canonical_url(url), &json!({}), &linked, "now")
    };
    assert_eq!(
        link("https://github.com/A/b/pull/3/files")["host"],
        "github.com"
    );
    let git_cafe = link("https://git.cafe/A/b/pull/3/files");
    assert_eq!(git_cafe["url"], "https://git.cafe/a/b/pulls/3");
    let isolated = |worktree_path| {
        let safety = &services.checkpoint_restore_safety;
        safety.is_checkpoint_restore_isolated("a", worktree_path, "/work/tree", &[])
    };
    assert!(isolated(Some("/work/tree")).await.unwrap());
    assert!(!isolated(None).await.unwrap());
    world.restore_safety.shared.store(true, Ordering::SeqCst);
    assert!(!isolated(Some("/work/tree")).await.unwrap());
}

/// The error of an open function is lost in a reaction, so the replay reads it here.
#[tokio::test]
async fn the_first_open_function_is_kept_and_whether_the_call_reached_one() {
    let reaction = tokio::spawn(async { unported_system("a reaction's") });
    reaction.await.unwrap();
    let mut reached = Reached {
        function: "a reaction's",
        by_call: false,
    };
    assert_eq!(REACHED.get(), Some(reached));
    unported_system("the call's");
    reached.by_call = true;
    assert_eq!(REACHED.take(), Some(reached));
}

/// Every sequence does what Node did, up to where `waiting.txt` says that it waits.
#[tokio::test]
async fn recorded_sequences_do_what_node_did() {
    replay_all(false).await;
}

/// On a server the reads have a connection of their own, which must see every commit in time.
#[tokio::test]
async fn recorded_sequences_do_what_node_did_when_reads_have_their_own_connection() {
    replay_all(true).await;
}

async fn replay_all(reader: bool) {
    let recording = sequences();
    let (mut waiting, mut different) = (Vec::new(), Vec::new());
    for sequence in &recording.sequences {
        let world = World::with(WorldOptions {
            reader,
            ..options(sequence)
        })
        .await;
        match replay(sequence, &world).await {
            Outcome::Same => {}
            Outcome::Waits(waits) => {
                let (lot, name) = (&sequence.lot, &sequence.name);
                let Waits {
                    compared,
                    operation,
                    function,
                } = waits;
                waiting.push(format!(
                    "[{lot}] {name}: {compared} the same, then {function} ({operation})"
                ));
            }
            Outcome::Differs(found) => different.push(found),
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n\n"));
    waiting.sort();
    compare_with_list(&waiting);
}

/// `waiting.txt` has a line for each sequence that waits, so that none waits earlier unnoticed.
fn compare_with_list(waiting: &[String]) {
    if std::env::var_os("UPDATE_WAITING").is_some() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/orchestrator/world/waiting.txt"
        );
        let lines: String = waiting.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(path, lines).unwrap();
        return;
    }
    let listed: Vec<&str> = include_str!("waiting.txt").lines().collect();
    let gone = listed
        .iter()
        .filter(|line| !waiting.iter().any(|now| now == *line));
    let new = waiting
        .iter()
        .filter(|line| !listed.contains(&line.as_str()));
    let changes: Vec<String> = gone
        .map(|line| format!("- {line}"))
        .chain(new.map(|line| format!("+ {line}")))
        .collect();
    assert!(
        listed == waiting,
        "waiting.txt is not what waits now. If this is progress, run this test with \
         UPDATE_WAITING=1 and commit the file.\n{}",
        changes.join("\n")
    );
}

fn options(sequence: &Sequence) -> WorldOptions {
    let settings = &sequence.options["settings"];
    WorldOptions {
        max_runtime_mode: match sequence.options["maxRuntimeMode"].as_str() {
            None => None,
            Some("auto-accept-edits") => Some("auto-accept-edits"),
            Some("approval-required") => Some("approval-required"),
            Some(mode) => panic!("no recorded sequence has the ceiling {mode}"),
        },
        settings: if settings.is_null() {
            json!({})
        } else {
            settings.clone()
        },
        project: false,
        ..WorldOptions::default()
    }
}
