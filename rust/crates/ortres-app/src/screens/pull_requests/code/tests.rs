use core::prelude::v1::test;
use serde_json::json;

use super::model::{Viewed, is_rate_limit, pending_comment};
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
