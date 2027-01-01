use core::prelude::v1::test;
use serde_json::json;

use super::model::{Viewed, is_rate_limit, on_pull_request, pending_comment};
use crate::screens::thread::panel::diff::comment::on_diff;
use crate::screens::thread::panel::diff::patch::{Document, LineKind, Section};

fn document() -> Document {
    Document::read(vec![Section {
        folder: String::new(),
        patch: include_str!("fixture.patch").to_owned(),
    }])
}

fn comment_on(kinds: [LineKind; 2], ranges: bool) -> serde_json::Value {
    let document = document();
    let file = document.files.iter().find(|it| it.path == "src/pump.ts");
    let file = file.unwrap();
    let at = |kind| file.lines.iter().position(|it| it.kind == kind).unwrap();
    let comment = on_diff(&document, file, at(kinds[0]), at(kinds[1]), "Why?").unwrap();
    pending_comment(1, &document, &comment, ranges)
        .unwrap()
        .payload
}

#[test]
fn a_comment_names_the_line_the_way_the_host_counts() {
    assert_eq!(
        comment_on([LineKind::Added, LineKind::Added], true),
        json!({
            "path": "src/pump.ts",
            "position": { "kind": "added", "newLine": 39 },
            "body": "Why?",
        })
    );
    assert_eq!(
        comment_on([LineKind::Removed, LineKind::Removed], true)["position"],
        json!({ "kind": "deleted", "oldLine": 39 })
    );
    assert_eq!(
        comment_on([LineKind::Context, LineKind::Context], true)["position"],
        json!({ "kind": "context", "oldLine": 36, "newLine": 36, "side": "right" })
    );
}

/// A comment on the first added line of `src/pump.ts` of `document`.
fn on_added(document: &Document) -> crate::screens::thread::panel::diff::comment::Comment {
    let file = document.files.iter().find(|it| it.path == "src/pump.ts");
    let file = file.unwrap();
    let added = |it: &crate::screens::thread::panel::diff::patch::Line| it.kind == LineKind::Added;
    let at = file.lines.iter().position(added).unwrap();
    on_diff(document, file, at, at, "Why?").unwrap()
}

#[test]
fn a_comment_of_a_chat_goes_only_to_the_same_lines() {
    let document = document();
    let comment = on_added(&document);
    let found = on_pull_request(&document, &comment).unwrap();
    assert_eq!(found, comment);

    // The chat has changed the line since it was pushed.
    let mut other = comment.clone();
    other.excerpt.push_str(" // later");
    assert_eq!(on_pull_request(&document, &other), None);
    let mut moved = comment.clone();
    moved.excerpt = moved.excerpt.replace("+39,", "+40,");
    assert_eq!(on_pull_request(&document, &moved), None);
    moved.path = "src/other.ts".to_owned();
    assert_eq!(on_pull_request(&document, &moved), None);
}

#[test]
fn a_comment_is_known_on_the_host_by_its_place_and_words() {
    let document = document();
    let held = pending_comment(1, &document, &on_added(&document), true).unwrap();
    assert!(held.is_on_host(Some("src/pump.ts"), Some(39), "Why?\n"));
    assert!(!held.is_on_host(Some("src/pump.ts"), Some(40), "Why?"));
    assert!(!held.is_on_host(Some("src/pump.ts"), Some(39), "Why not?"));
}

#[test]
fn a_range_needs_a_host_that_takes_one() {
    let lines = [LineKind::Context, LineKind::Added];
    assert_eq!(
        comment_on(lines, true)["startPosition"],
        json!({ "kind": "context", "oldLine": 36, "newLine": 36, "side": "right" })
    );
    let single = comment_on(lines, false);
    assert!(single.get("startPosition").is_none());
    assert_eq!(single["position"]["newLine"], 39);
}

#[test]
fn a_tick_holds_until_the_host_answers() {
    let mut viewed = Viewed::default();
    viewed.read(&json!({ "truncated": false, "files": [
        { "path": "a", "state": "viewed" },
        { "path": "b", "state": "dismissed" },
    ]}));
    assert!(viewed.is_viewed("a") && viewed.is_stale("b") && !viewed.is_viewed("b"));

    viewed.press("b", true);
    assert!(viewed.is_viewed("b") && !viewed.is_stale("b"));
    viewed.settle("b", true, false);
    assert!(!viewed.is_viewed("b") && viewed.is_stale("b"));

    viewed.press("a", false);
    viewed.press("a", true);
    viewed.settle("a", false, true);
    assert!(viewed.is_viewed("a"));
}

#[test]
fn tells_a_rate_limit_from_another_failure() {
    assert!(is_rate_limit("API Rate limit exceeded"));
    assert!(!is_rate_limit("not found"));
}

#[test]
fn comments_that_wait_are_read_back() {
    use super::drafts::{FILE, counts, key, load, store};
    use super::model::{PendingComment, Progress};
    let folder = std::env::temp_dir().join(format!("ortres-review-drafts-{}", std::process::id()));
    let path = folder.join(FILE);
    let held = PendingComment {
        id: 1,
        place: "a.rs:3".to_owned(),
        body: "Why?".to_owned(),
        payload: serde_json::json!({ "path": "a.rs" }),
        progress: Progress::Waiting,
    };
    let one = key("project", Some("Example.com"), "Owner/Name", 7);
    assert_eq!(one, key("project", Some("example.com"), "owner/name", 7));
    store(&path, &one, std::slice::from_ref(&held)).expect("written");
    assert_eq!(load(&path, &one), std::slice::from_ref(&held));
    assert_eq!(counts(&path)[&one], 1);
    // The app was closed while the comment was on its way.
    let sending = PendingComment {
        progress: Progress::Sending,
        ..held
    };
    store(&path, &one, &[sending]).expect("written");
    assert_eq!(load(&path, &one)[0].progress, Progress::Unsure);
    store(&path, &one, &[]).expect("written");
    assert!(load(&path, &one).is_empty());
    let _ = std::fs::remove_dir_all(folder);
}
