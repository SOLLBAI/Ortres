use std::collections::HashMap;
use std::sync::atomic::Ordering;

use serde_json::json;

use super::{World, WorldOptions};
use crate::orchestrator::closure::{REACHED, Reached, unported_system};
use crate::orchestrator::helpers::legacy_pull_request_link;
use crate::orchestrator::recorded::{Outcome, Sequence, Waits, recoveries, replay, sequences};

/// Where Rust does something else than the recorded Node on purpose. What comes after such an
/// operation is not compared.
const CHANGED_ON_PURPOSE: [&str; 7] = [
    // A message that releases a held queue waits behind it.
    "a user's message after a stop releases the queue: operation 9 (",
    "a message after a failed worktree waits: operation 9 (",
    "a crash cuts a running turn: operation 14 (",
    // A wake whose run failed before its prompt is told again.
    "a restart finds the results it had not told: operation 22 (",
    // A watch that Stop ended keeps when.
    "stops a running turn and holds its queue: operation 9 (",
    "stops an idle thread: operation 4 (",
    "a stop reaches a run that ended: operation 9 (",
];

fn changed_on_purpose(found: &str) -> bool {
    CHANGED_ON_PURPOSE
        .iter()
        .any(|change| found.starts_with(change))
}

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
        safety.is_checkpoint_restore_isolated("a", worktree_path, "/work/tree", &[], false)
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

/// A new server does with the threads of the one before it what Node's did.
#[tokio::test]
async fn recorded_recoveries_do_what_node_did() {
    let mut different = Vec::new();
    for reader in [false, true] {
        for sequence in &recoveries().sequences {
            let world = World::with(WorldOptions {
                reader,
                ..options(sequence)
            })
            .await;
            match replay(sequence, &world).await {
                Outcome::Same => {}
                Outcome::Waits(waits) => different.push(format!("{}: {waits:?}", sequence.name)),
                Outcome::Differs(found) if changed_on_purpose(&found) => {}
                Outcome::Differs(found) => different.push(found),
            }
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n\n"));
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
            Outcome::Differs(found) if changed_on_purpose(&found) => {}
            Outcome::Differs(found) => different.push(found),
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n\n"));
    waiting.sort();
    compare_with_list(&waiting);
}

/// `waiting.txt` has a line for each sequence that waits, so that none waits earlier unnoticed.
/// `UPDATE_WAITING=1` writes it, but only further progress; `UPDATE_WAITING=worse` writes anything,
/// for a new recorded sequence.
fn compare_with_list(waiting: &[String]) {
    let listed: Vec<&str> = include_str!("waiting.txt").lines().collect();
    if let Some(mode) = std::env::var_os("UPDATE_WAITING") {
        let worse = setbacks(&listed, waiting);
        assert!(
            worse.is_empty() || mode == "worse",
            "waiting.txt stays as it is, because these did more of what Node did before:\n{}",
            worse.join("\n")
        );
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/orchestrator/world/waiting.txt"
        );
        let lines: String = waiting.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(path, lines).unwrap();
        return;
    }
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

/// The sequence of a line of `waiting.txt`, and how many of its operations are the same.
fn progress(line: &str) -> (&str, usize) {
    let (sequence, _) = line.split_once(" the same, then ").unwrap();
    let (sequence, compared) = sequence.rsplit_once(": ").unwrap();
    (sequence, compared.parse().unwrap())
}

/// What `waiting` has that `listed` was already past: a smaller number, and a sequence that did not
/// wait.
fn setbacks(listed: &[&str], waiting: &[String]) -> Vec<String> {
    let before: HashMap<&str, usize> = listed.iter().map(|line| progress(line)).collect();
    let worse = waiting.iter().filter_map(|line| {
        let (sequence, compared) = progress(line);
        match before.get(sequence) {
            None => Some(format!("{line}, and did not wait before")),
            Some(before) if compared < *before => Some(format!("{line}, and was at {before}")),
            Some(_) => None,
        }
    });
    worse.collect()
}

#[test]
fn a_list_that_lost_progress_is_not_written() {
    let listed = [
        "[a] x: 5 the same, then f (op)",
        "[a] y: 2 the same, then f (op)",
    ];
    let now = |lines: &[&str]| -> Vec<String> {
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        setbacks(&listed, &lines)
    };
    assert!(now(&listed).is_empty());
    assert!(now(&["[a] x: 10 the same, then g (other)"]).is_empty());
    let fewer = "[a] x: 4 the same, then f (op)";
    assert_eq!(now(&[fewer]), [format!("{fewer}, and was at 5")]);
    let new = "[a] z: 9 the same, then f (op)";
    assert_eq!(now(&[new]), [format!("{new}, and did not wait before")]);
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
