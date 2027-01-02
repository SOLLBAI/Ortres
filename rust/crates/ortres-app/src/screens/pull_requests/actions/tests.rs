use core::prelude::v1::test;

use super::stack::{Layer, Stack};
use super::*;
use crate::screens::pull_requests::detail::tests::recorded_detail;

fn stack() -> Stack {
    let layer = |number, state: &str, is_draft| Layer {
        number,
        title: None,
        is_draft: Some(is_draft),
        head_sha: Some(format!("sha-{number}")),
        head_branch: format!("layer-{number}"),
        state: state.to_owned(),
    };
    Stack {
        number: 7,
        base: "main".to_owned(),
        layers: vec![
            layer(1, "merged", false),
            layer(2, "open", false),
            layer(3, "open", false),
            layer(4, "open", true),
        ],
    }
}

#[test]
fn merging_a_stack_takes_the_open_layers_up_to_this_one() {
    let (target, extra) = stack()
        .request(3, StackAction::Merge, "squash", Some("sha-3"))
        .unwrap();
    assert_eq!(target, 3);
    assert_eq!(
        extra,
        json!({
            "stackNumber": 7,
            "expectedStackHeads": [
                { "number": 2, "headSha": "sha-2" },
                { "number": 3, "headSha": "sha-3" },
            ],
            "action": "merge",
            "mergeMethod": "squash",
            "expectedHeadSha": "sha-3",
        })
    );
    // A draft on top blocks its own merge, not a rebase of the stack.
    assert!(!stack().is_possible(4, StackAction::Merge));
    let (target, extra) = stack()
        .request(2, StackAction::Rebase, "squash", Some("sha-2"))
        .unwrap();
    assert_eq!(target, 4);
    assert_eq!(extra["updateMethod"], "rebase");
    assert_eq!(extra.get("expectedHeadSha"), None);
}

#[test]
fn the_menu_offers_what_the_state_allows() {
    let detail = recorded_detail();
    let open = offers(&detail, Some(Primary::EnableAutoMerge), true);
    assert_eq!(
        open,
        Offers {
            draft_toggle: true,
            merge_now: true,
            merge_methods: true,
            ..Offers::default()
        }
    );
    // In a stack the layers merge together.
    assert!(!offers(&detail, None, false).merge_now);
    // Unresolved threads block an immediate merge, but auto-merge can still be armed.
    let blocked = Detail {
        unresolved_threads_block_merge: Some(true),
        ..recorded_detail()
    };
    let blocked_offers = offers(&blocked, Some(Primary::Merge), true);
    assert!(!blocked_offers.merge_now);
    assert!(!blocked_offers.merge_methods);
    assert!(blocked_offers.enable_auto_merge);
    let merged = Detail {
        state: "merged".to_owned(),
        ..recorded_detail()
    };
    assert_eq!(
        offers(&merged, Some(Primary::Merged), true),
        Offers {
            delete_branch: true,
            ..Offers::default()
        }
    );
}

#[test]
fn checks_are_summed_up_by_what_needs_someone_first() {
    let detail = recorded_detail();
    assert_eq!(summarize_checks(&detail.checks), "1 of 4 failing");
    assert_eq!(summarize_checks(&detail.checks[..2]), copy::ALL_PASSED);
    assert_eq!(summarize_checks(&[]), copy::NO_CHECKS_REPORTED);
    let groups = checks::check_groups(&detail.checks);
    let names: Vec<_> = groups.iter().map(|(name, _)| *name).collect();
    assert_eq!(names[..2], [copy::FAILED, copy::IN_PROGRESS]);
    assert_eq!(groups[0].1[0].name, "greenhouse simulation");
    assert_eq!(groups[1].1[0].name, "lint");
    let all: usize = groups.iter().map(|(_, members)| members.len()).sum();
    assert_eq!(all, detail.checks.len());
}
