use core::prelude::v1::test;

use super::model::conversations;
use super::*;
use crate::screens::pull_requests::detail::tests::{recorded_activity, recorded_detail};

#[test]
fn the_timeline_runs_from_the_newest_event_and_groups_comments() {
    let (detail, activity) = (recorded_detail(), recorded_activity());
    let items = conversations(&activity);
    let rows = timeline(&detail, &activity.commits, &items, true);
    assert_eq!(rows.last(), Some(&Row::Commit(0)));
    assert!(matches!(&rows[0], Row::Conversation(index) if items[*index].id == "c7"));
    let grouped = rows
        .iter()
        .any(|row| matches!(row, Row::Comments(it) if it.len() == 2));
    assert!(grouped);
    let mut reversed = timeline(&detail, &activity.commits, &items, false);
    reversed.reverse();
    assert_eq!(reversed.len(), rows.len());
    assert_eq!(reversed[0], rows[0]);
}

#[test]
fn a_changed_row_leaves_the_others_measured() {
    let mut list = TabList::default();
    list.sync(vec![1, 2, 3]);
    list.sync(vec![1, 9, 8, 3]);
    assert_eq!(list.rows, [1, 9, 8, 3]);
    assert_eq!(list.state.item_count(), 4);
    list.sync(vec![1]);
    assert_eq!(list.state.item_count(), 1);
}
