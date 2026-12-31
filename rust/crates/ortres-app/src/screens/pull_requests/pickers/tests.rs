use core::prelude::v1::test;

use super::*;

fn picked(value: &Value, keys: &[&str]) -> SelectionDraft<Candidate> {
    let mut rows = parse_labels(value).labels;
    if rows.is_empty() {
        rows = parse_people(value)
            .candidates
            .iter()
            .map(person_row)
            .collect();
    }
    keys.iter().fold(SelectionDraft::default(), |draft, key| {
        let row = rows.iter().find(|row| row.key == *key).unwrap();
        toggle_selection(&draft, key, row.clone(), row.selected)
    })
}

#[test]
fn reviewers_are_taken_back_before_others_are_asked() {
    let people = json!({ "candidates": [
        { "id": "1", "kind": "user", "login": "fern", "isRequested": true },
        { "id": "2", "kind": "team", "login": "gardeners", "isRequested": false },
    ], "truncated": false });
    let writes = changes(
        PickerKind::Reviewers,
        &picked(&people, &["team:2", "user:1"]),
    );
    let payloads: Vec<_> = writes.iter().map(|it| it.payload.clone()).collect();
    assert_eq!(
        payloads,
        [
            json!({ "reviewers": [{ "id": "1", "kind": "user" }], "requested": false }),
            json!({ "reviewers": [{ "id": "2", "kind": "team" }], "requested": true }),
        ]
    );
    assert_eq!(writes[1].failure, "Could not ask gardeners for a review");
}

#[test]
fn a_label_put_on_and_taken_off_again_writes_nothing() {
    let labels = json!({ "candidates": [
        { "name": "bug", "color": "d73a4a", "description": "", "isApplied": false },
        { "name": "docs", "color": null, "description": null, "isApplied": true },
    ], "truncated": false });
    assert!(changes(PickerKind::Labels, &picked(&labels, &["bug", "bug"])).is_empty());
    let writes = changes(PickerKind::Labels, &picked(&labels, &["docs", "bug"]));
    assert_eq!(
        writes[0].payload,
        json!({ "labels": ["bug"], "applied": true })
    );
    assert_eq!(
        writes[1].payload,
        json!({ "labels": ["docs"], "applied": false })
    );
}

#[test]
fn only_six_hex_digits_are_a_colour() {
    assert!(label_color(Some("1d76db")).is_some());
    assert_eq!(label_color(Some("red")), None);
    assert_eq!(label_color(None), None);
}
