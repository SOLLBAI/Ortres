use std::io::Write as _;

use serde_json::json;

use super::{World, WorldOptions};
use crate::orchestrator::recorded::{Outcome, Sequence, replay, sequences};

/// Every sequence whose commands are all ported does what Node did. The others are counted.
#[tokio::test]
async fn recorded_sequences_do_what_node_did() {
    let recording = sequences();
    let (mut same, mut waiting, mut different) = (0, Vec::new(), Vec::new());
    for sequence in &recording.sequences {
        let world = World::with(options(sequence)).await;
        match replay(sequence, &world).await {
            Outcome::Same => same += 1,
            Outcome::Waits(number, what) => {
                waiting.push(format!("{}: {number} ({what})", sequence.name));
            }
            Outcome::Differs(found) => different.push(found),
        }
    }
    let mut report = std::io::stderr().lock();
    let (count, waiting) = (waiting.len(), waiting.join("\n  "));
    writeln!(
        report,
        "{same} sequences replayed, {count} wait:\n  {waiting}"
    )
    .unwrap();
    assert!(different.is_empty(), "{}", different.join("\n\n"));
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
