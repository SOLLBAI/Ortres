use core::prelude::v1::test;
use serde_json::json;

use super::*;

fn guide(run: Value, head: &str) -> Guide {
    let mut guide = Guide::default();
    guide.set_recorded(&json!({
        "guide": { "headSha": "a", "stops": [{ "title": "1" }, { "title": "2" }, { "title": "3" }] },
        "run": run,
        "currentHeadSha": head,
    }));
    guide.go_to(0);
    guide.seen.clear();
    guide
}

#[test]
fn stepping_marks_a_stop_read_and_ends_at_the_last() {
    let mut guide = guide(Value::Null, "a");
    guide.step(false);
    assert_eq!(guide.position, 0);
    for _ in 0..5 {
        guide.step(true);
    }
    assert_eq!(guide.position, 2);
    assert_eq!(guide.seen, HashSet::from([0, 1]));
}

#[test]
fn a_failed_run_counts_only_for_the_newest_commits() {
    let failed = json!({ "_tag": "Failed", "headSha": "b", "detail": "No model" });
    assert_eq!(guide(failed.clone(), "b").failure(), Some("No model"));
    assert!(guide(failed.clone(), "b").is_stale());
    assert_eq!(guide(failed, "c").failure(), None);
    let running = json!({ "_tag": "Running", "headSha": "a" });
    assert!(guide(running, "a").is_running());
}

#[test]
fn a_stop_counts_each_file_once() {
    let stop: Stop = serde_json::from_value(json!({
        "excerpts": [{ "path": "a.ts" }],
        "files": [{ "path": "a.ts" }, { "path": "b.ts", "note": "tests" }],
    }))
    .unwrap();
    assert_eq!(stop.file_count(), 2);
    assert_eq!(stop.other_files().len(), 1);
    assert_eq!(marker(1), "B");
    assert_eq!(marker(26), "27");
}
