#[derive(Debug, Clone, PartialEq)]
pub struct WorkGroupScrollAnchor {
    pub row_id: String,
    pub offset_within_row: f64,
    pub scroll_offset: f64,
}

/// Save the row at the current offset; a virtualizer's cached visible range can lag a fling.
/// `resolveWorkGroupScrollAnchor({ data, scroll, positionAtIndex })`.
/// `row_ids[i]` is `data[i].id`. `position_at_index` returns `None` for `undefined`.
pub fn resolve_work_group_scroll_anchor(
    row_ids: &[&str],
    scroll: f64,
    position_at_index: impl Fn(usize) -> Option<f64>,
) -> Option<WorkGroupScrollAnchor> {
    if row_ids.is_empty() || !scroll.is_finite() {
        return None;
    }
    let scroll_offset = scroll.max(0.0);
    let mut low: isize = 0;
    let mut high: isize = row_ids.len() as isize - 1;
    let mut index: usize = 0;
    let mut row_top = position_at_index(0)?;
    if !row_top.is_finite() {
        return None;
    }

    while low <= high {
        let middle = usize::try_from((low + high) / 2).ok()?;
        let top = position_at_index(middle)?;
        if !top.is_finite() {
            return None;
        }
        if top <= scroll_offset {
            index = middle;
            row_top = top;
            low = middle as isize + 1;
        } else {
            high = middle as isize - 1;
        }
    }

    let row_id = row_ids.get(index)?;
    Some(WorkGroupScrollAnchor {
        row_id: (*row_id).to_owned(),
        offset_within_row: (scroll_offset - row_top).max(0.0),
        scroll_offset,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn ids() -> Vec<String> {
        (0..18).map(|index| format!("call-{index}")).collect()
    }

    fn anchor(
        row_id: &str,
        offset_within_row: f64,
        scroll_offset: f64,
    ) -> Option<WorkGroupScrollAnchor> {
        Some(WorkGroupScrollAnchor {
            row_id: row_id.to_owned(),
            offset_within_row,
            scroll_offset,
        })
    }

    fn resolve_fixture(scroll: f64) -> Option<WorkGroupScrollAnchor> {
        let ids = ids();
        let row_ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        resolve_work_group_scroll_anchor(&row_ids, scroll, |index| Some(index as f64 * 33.0))
    }

    #[test]
    fn returns_to_the_top_after_a_fast_flick() {
        assert_eq!(resolve_fixture(0.0), anchor("call-0", 0.0, 0.0));
    }

    #[test]
    fn finds_the_row_at_the_scroll_offset() {
        assert_eq!(resolve_fixture(1.0), anchor("call-0", 1.0, 1.0));
        assert_eq!(resolve_fixture(33.0), anchor("call-1", 0.0, 33.0));
        assert_eq!(resolve_fixture(34.0), anchor("call-1", 1.0, 34.0));
        assert_eq!(resolve_fixture(100.0), anchor("call-3", 1.0, 100.0));
        assert_eq!(resolve_fixture(560.0), anchor("call-16", 32.0, 560.0));
        assert_eq!(resolve_fixture(561.0), anchor("call-17", 0.0, 561.0));
        assert_eq!(resolve_fixture(10000.0), anchor("call-17", 9439.0, 10000.0));
        assert_eq!(resolve_fixture(16.5), anchor("call-0", 16.5, 16.5));
    }

    #[test]
    fn clamps_a_negative_scroll_to_zero() {
        assert_eq!(resolve_fixture(-5.0), anchor("call-0", 0.0, 0.0));
    }

    #[test]
    fn rejects_non_finite_scrolls_and_empty_rows() {
        let ids = ids();
        let row_ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(
            resolve_work_group_scroll_anchor(&row_ids, f64::NAN, |index| Some(index as f64)),
            None
        );
        assert_eq!(
            resolve_work_group_scroll_anchor(&row_ids, f64::INFINITY, |index| Some(index as f64)),
            None
        );
        assert_eq!(
            resolve_work_group_scroll_anchor(&[], 0.0, |index| Some(index as f64)),
            None
        );
    }

    #[test]
    fn rejects_missing_or_non_finite_row_tops() {
        let ids = ids();
        let row_ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(
            resolve_work_group_scroll_anchor(&row_ids, 0.0, |index| {
                (index != 0).then_some(index as f64 * 33.0)
            }),
            None
        );
        assert_eq!(
            resolve_work_group_scroll_anchor(&row_ids, 50.0, |index| {
                (index != 8).then_some(index as f64 * 33.0)
            }),
            None
        );
        assert_eq!(
            resolve_work_group_scroll_anchor(&row_ids, 50.0, |index| {
                Some(if index == 8 {
                    f64::NAN
                } else {
                    index as f64 * 33.0
                })
            }),
            None
        );
    }

    #[test]
    fn keeps_the_first_row_when_every_top_is_past_the_scroll() {
        let ids = ids();
        let row_ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(
            resolve_work_group_scroll_anchor(&row_ids, 5.0, |index| {
                Some(10.0 + index as f64 * 33.0)
            }),
            anchor("call-0", 0.0, 5.0)
        );
    }

    #[test]
    fn uses_the_last_row_at_or_before_the_scroll() {
        let row_ids = ["a", "b", "c", "d", "e"];
        let tops = [0.0, 10.0, 50.0, 51.0, 200.0];
        assert_eq!(
            resolve_work_group_scroll_anchor(&row_ids, 51.0, |index| tops.get(index).copied()),
            anchor("d", 0.0, 51.0)
        );
    }
}
