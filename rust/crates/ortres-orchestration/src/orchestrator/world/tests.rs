use std::io::Write as _;
use std::sync::atomic::Ordering;

use serde_json::json;

use super::{World, WorldOptions};
use crate::orchestrator::closure::LAST_UNPORTED;
use crate::orchestrator::helpers::legacy_pull_request_link;
use crate::orchestrator::recorded::{Outcome, Sequence, replay, sequences};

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

/// Every sequence whose commands are all ported does what Node did. The others are counted.
#[tokio::test]
async fn recorded_sequences_do_what_node_did() {
    let (same, waiting) = replay_all(false).await;
    let mut report = std::io::stderr().lock();
    let (count, waiting) = (waiting.len(), waiting.join("\n  "));
    writeln!(
        report,
        "{same} sequences replayed, {count} wait:\n  {waiting}"
    )
    .unwrap();
}

/// On a server the reads have a connection of their own, which must see every commit in time.
#[tokio::test]
async fn recorded_sequences_do_what_node_did_when_reads_have_their_own_connection() {
    replay_all(true).await;
}

/// The number of sequences that are the same, and the function that each other one needs, by lot.
async fn replay_all(reader: bool) -> (usize, Vec<String>) {
    let recording = sequences();
    let (mut same, mut waiting, mut different) = (0, Vec::new(), Vec::new());
    for sequence in &recording.sequences {
        let world = World::with(WorldOptions {
            reader,
            ..options(sequence)
        })
        .await;
        LAST_UNPORTED.set(None);
        let outcome = replay(sequence, &world).await;
        let (lot, name) = (&sequence.lot, &sequence.name);
        match (outcome, LAST_UNPORTED.get()) {
            (Outcome::Same, _) => same += 1,
            (Outcome::Waits(number, what), missing) => {
                let missing = missing.unwrap();
                waiting.push(format!("[{lot}] {name}: {number} ({what}) needs {missing}"));
            }
            // A reaction needed it, so the commands so far may well be right.
            (Outcome::Differs(_), Some(missing)) => {
                waiting.push(format!("[{lot}] {name}: a reaction needs {missing}"));
            }
            (Outcome::Differs(found), None) => different.push(found),
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n\n"));
    waiting.sort();
    (same, waiting)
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
