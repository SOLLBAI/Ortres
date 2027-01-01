use pretty_assertions::assert_eq;

use super::*;

fn moved(to: &str, at: &str, reason: &str) -> HeadMove {
    HeadMove {
        to: to.to_owned(),
        at: at.to_owned(),
        reason: reason.to_owned(),
    }
}

fn previous(head: &str, at: &str, count: usize) -> Previous {
    Previous {
        commit: "c0".to_owned(),
        tree: "70".to_owned(),
        captured_at: "1".to_owned(),
        head: head.to_owned(),
        mark: Some((at.to_owned(), count)),
    }
}

#[test]
fn reads_the_moves_of_head() {
    assert_eq!(
        parse_head_move("0af1 HEAD@{1700000000} checkout: moving from a to b} c"),
        Some(moved(
            "0af1",
            "1700000000",
            "checkout: moving from a to b} c"
        ))
    );
    assert_eq!(
        parse_head_move("0af1 HEAD@{1} "),
        Some(moved("0af1", "1", ""))
    );
    for line in [
        "",
        "0af1 HEAD@{2 days ago} commit: x",
        "0AF1 HEAD@{1} commit: x",
        " HEAD@{1} commit: x",
        "0af1 HEAD@{} commit: x",
        "0af1 HEAD@{1}",
        "0af1 HEAD@{1} commit: x\u{2028}y",
    ] {
        assert_eq!(parse_head_move(line), None, "{line:?}");
    }
}

#[test]
fn marks_where_the_reflog_stood_and_how_many_moves_that_second_had() {
    let moves = [
        moved("b", "20", "checkout: moving from a to b"),
        moved("a", "20", "commit: a"),
        moved("0", "10", "commit (initial): 0"),
    ];
    assert_eq!(head_mark(&moves, "b").as_deref(), Some("20 2"));
    assert_eq!(head_mark(&moves, "a"), None);
    assert_eq!(head_mark(&[], "a"), None);
}

#[test]
fn the_message_carries_the_mark_that_the_next_checkpoint_reads() {
    let message = checkpoint_message("refs/t3/x", Some("20 2"), &[]);
    assert_eq!(
        message,
        "t3 checkpoint ref=refs/t3/x\n\nT3-Head-Moved-At: 20 2"
    );
    assert_eq!(
        checkpoint_message("refs/t3/x", None, &[]),
        "t3 checkpoint ref=refs/t3/x"
    );
    assert_eq!(
        checkpoint_message("refs/t3/x", None, &["big.bin".to_owned()]),
        "t3 checkpoint ref=refs/t3/x\n\nT3-Checkpoint-Skipped-Paths: [\"big.bin\"]"
    );

    let shown = format!("c1 71 1700 aa bb\n{message}\n\n");
    let previous = parse_previous(&shown).unwrap();
    assert_eq!(previous.commit, "c1");
    assert_eq!(previous.tree, "71");
    assert_eq!(previous.captured_at, "1700");
    assert_eq!(previous.head, "aa");
    assert_eq!(previous.mark, Some(("20".to_owned(), 2)));
    for trailer in ["20", "20 x", "20 2 ", "x 2", ""] {
        assert_eq!(
            parse_head_mark(&format!("{HEAD_MARK_TRAILER}: {trailer}")),
            None
        );
    }
}

#[test]
fn finds_the_switches_since_the_previous_checkpoint() {
    let moves = [
        moved("a", "30", "checkout: moving from b to a"),
        moved("b", "30", "commit: b"),
        moved("b0", "20", "checkout: moving from b0 to b0"),
        moved("b0", "20", "checkout: moving from a to b0"),
        moved("a", "20", "reset: moving to a"),
        moved("x", "20", "commit: x"),
        moved("0", "10", "commit (initial): 0"),
    ];
    // Two moves of second 20 were seen, so the previous checkpoint stood at the reset.
    assert_eq!(
        switches_since(&moves, &previous("a", "20", 2)),
        Some(vec![("a", "b0"), ("b", "a")])
    );
    assert_eq!(
        switches_since(&moves, &previous("a", "30", 2)),
        Some(vec![])
    );
    // The commit the mark leads to is not the one the checkpoint was made on.
    assert_eq!(switches_since(&moves, &previous("b", "20", 2)), None);
    // More moves than that second has, a second that is gone, and no mark.
    assert_eq!(switches_since(&moves, &previous("0", "10", 9)), None);
    assert_eq!(switches_since(&moves, &previous("a", "15", 1)), None);
    let mut unmarked = previous("a", "20", 2);
    unmarked.mark = None;
    assert_eq!(switches_since(&moves, &unmarked), None);
}

#[test]
fn does_not_place_a_mark_in_a_second_where_the_scan_ended() {
    let mut moves = vec![moved("a", "20", "checkout: moving from b to a")];
    moves.resize_with(HEAD_MOVES_SCAN_LIMIT, || moved("b", "20", "commit: b"));
    assert_eq!(switches_since(&moves, &previous("b", "20", 1)), None);
    moves.pop();
    assert_eq!(
        switches_since(&moves, &previous("b", "20", HEAD_MOVES_SCAN_LIMIT - 2)),
        Some(vec![("b", "a")])
    );
}

#[test]
fn a_changed_path_takes_the_version_of_the_destination() {
    let old = "1".repeat(40);
    let new = "2".repeat(40);
    let line =
        |modes: &str, status: &str| format!(":{modes} {old} {new} {status}\t\"caf\\303\\251\tx\"");
    assert_eq!(
        index_info(&line("100644 100755", "M")),
        Some(format!("100755 {new}\t\"caf\\303\\251\tx\""))
    );
    assert_eq!(
        index_info(&line("100644 000000", "D")),
        Some(format!("000000 {new}\t\"caf\\303\\251\tx\""))
    );
    assert_eq!(index_info(&line("160000 100644", "T")), None);
    assert_eq!(index_info(&line("100644 160000", "T")), None);
    assert_eq!(index_info(""), None);
}
