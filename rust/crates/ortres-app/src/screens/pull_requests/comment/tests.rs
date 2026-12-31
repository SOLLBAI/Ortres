use core::prelude::v1::test;

use super::composer::can_submit;
use super::reactions::{overlay, tooltip};
use super::*;
use crate::screens::pull_requests::detail::model::Reaction;

fn reaction(content: &str, count: u64, mine: bool) -> Reaction {
    Reaction {
        content: content.to_owned(),
        count,
        actors: Vec::new(),
        viewer_has_reacted: mine,
    }
}

fn pending(content: &str, reacted: bool) -> PendingReaction {
    PendingReaction {
        subject: "c1".to_owned(),
        content: content.to_owned(),
        reacted,
        sending: true,
    }
}

#[test]
fn a_reaction_shows_before_the_host_takes_it() {
    let host = [reaction("heart", 1, true), reaction("thumbs-up", 2, false)];
    let changes = [
        pending("heart", false),
        pending("thumbs-up", true),
        pending("eyes", true),
    ];
    let shown = overlay(&host, "c1", &changes);
    assert_eq!(
        shown,
        [reaction("thumbs-up", 3, true), reaction("eyes", 1, true)]
    );
    assert_eq!(overlay(&host, "c2", &changes).len(), 2);
}

#[test]
fn a_reaction_names_the_first_people() {
    let named = Reaction {
        actors: vec!["fern".to_owned(), "moss".to_owned()],
        ..reaction("heart", 5, false)
    };
    assert_eq!(
        tooltip(&named, "heart"),
        "fern, moss, and 3 others reacted with heart emoji"
    );
    assert_eq!(
        tooltip(&reaction("heart", 1, true), "heart"),
        "You reacted with heart emoji"
    );
}

#[test]
fn only_an_approval_needs_no_words() {
    assert!(can_submit("approve", "github", "", 0));
    assert!(!can_submit("comment", "github", "  ", 0));
    assert!(can_submit("request-changes", "forgejo", "Rename it", 0));
    assert!(can_submit("request-changes", "github", "", 1));
    assert!(!can_submit("request-changes", "forgejo", "", 1));
}

#[test]
fn a_long_comment_starts_folded() {
    assert!(!is_long("short\ncomment"));
    assert!(is_long(&"line\n".repeat(20)));
    assert_eq!(review_state_label("NEEDS_WORK"), "Needs work");
}
