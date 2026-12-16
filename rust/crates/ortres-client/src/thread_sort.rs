use std::cmp::Ordering;

/// `Date.parse` for the ISO forms below, `None` where Node gives `NaN` or the form is not accepted.
///
/// Accepted grammar (per K28 spec):
/// `YYYY-MM-DD ("T"|"t"|" ") HH:MM [":" SS ["." F+]] ("Z"|"z"|("+"|"-") HH ":" MM)`
/// - Rolls over days past month end like Node.
/// - Hour 24 only when minutes/seconds/ms all zero.
/// - Offset subtracted.
/// - Other forms (date-only, year-only, no offset) -> None (doc comment per spec).
///
/// Server never sends date-only/year-only/no-offset forms, they return None.
pub fn to_sortable_timestamp(iso: Option<&str>) -> Option<i64> {
    let s = iso?;
    if s.is_empty() || s.len() < 17 {
        return None;
    }
    let bytes = s.as_bytes();
    if !bytes[0..4].iter().all(|b| b.is_ascii_digit())
        || bytes[4] != b'-'
        || !bytes[5..7].iter().all(|b| b.is_ascii_digit())
        || bytes[7] != b'-'
        || !bytes[8..10].iter().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let sep = bytes[10];
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    let year: i32 = (bytes[0] - b'0') as i32 * 1000
        + (bytes[1] - b'0') as i32 * 100
        + (bytes[2] - b'0') as i32 * 10
        + (bytes[3] - b'0') as i32;
    let month: u32 = (bytes[5] - b'0') as u32 * 10 + (bytes[6] - b'0') as u32;
    let day: u32 = (bytes[8] - b'0') as u32 * 10 + (bytes[9] - b'0') as u32;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time_str = &s[11..];
    if time_str.len() < 5 {
        return None;
    }
    let tb = time_str.as_bytes();
    if !tb[0..2].iter().all(|b| b.is_ascii_digit())
        || tb[2] != b':'
        || !tb[3..5].iter().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let hour: u32 = (tb[0] - b'0') as u32 * 10 + (tb[1] - b'0') as u32;
    let minute: u32 = (tb[3] - b'0') as u32 * 10 + (tb[4] - b'0') as u32;
    if hour > 24 || minute > 59 {
        return None;
    }
    let mut idx = 5usize;
    let mut second: u32 = 0;
    let mut millis: u32 = 0;
    if idx < tb.len() && tb[idx] == b':' {
        if idx + 3 > tb.len() || !tb[idx + 1..idx + 3].iter().all(|b| b.is_ascii_digit()) {
            return None;
        }
        second = (tb[idx + 1] - b'0') as u32 * 10 + (tb[idx + 2] - b'0') as u32;
        if second > 59 {
            return None;
        }
        idx += 3;
        if idx < tb.len() && tb[idx] == b'.' {
            idx += 1;
            let frac_start = idx;
            while idx < tb.len() && tb[idx].is_ascii_digit() {
                idx += 1;
            }
            if frac_start == idx {
                return None;
            }
            let frac = &time_str[frac_start..idx];
            let mut ms_str = String::new();
            for (i, ch) in frac.chars().enumerate() {
                if i < 3 {
                    ms_str.push(ch);
                }
            }
            while ms_str.len() < 3 {
                ms_str.push('0');
            }
            millis = ms_str.parse::<u32>().unwrap_or(0);
        }
    }
    if hour == 24 && (minute != 0 || second != 0 || millis != 0) {
        return None;
    }
    if idx >= tb.len() {
        return None;
    }
    let tz_part = &time_str[idx..];
    let tz_bytes = tz_part.as_bytes();
    let offset_minutes: i32 = if tz_bytes.len() == 1 && (tz_bytes[0] == b'Z' || tz_bytes[0] == b'z')
    {
        0
    } else {
        if tz_bytes.len() != 6
            || (tz_bytes[0] != b'+' && tz_bytes[0] != b'-')
            || tz_bytes[3] != b':'
        {
            return None;
        }
        if !tz_bytes[1..3].iter().all(|b| b.is_ascii_digit())
            || !tz_bytes[4..6].iter().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let off_h: i32 = (tz_bytes[1] - b'0') as i32 * 10 + (tz_bytes[2] - b'0') as i32;
        let off_m: i32 = (tz_bytes[4] - b'0') as i32 * 10 + (tz_bytes[5] - b'0') as i32;
        if off_h > 23 || off_m > 59 {
            return None;
        }
        let total = off_h * 60 + off_m;
        if tz_bytes[0] == b'+' { total } else { -total }
    };

    let mut d = day as i32;
    let mut h = hour as i32;
    if h == 24 {
        h = 0;
        d += 1;
    }

    fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
        let y = y - i32::from(m <= 2);
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy as i32;
        era as i64 * 146097 + doe as i64 - 719468
    }

    let base_days = days_from_civil(year, month, 1);
    let days = base_days + (d as i64 - 1);
    let mut time_ms: i64 =
        (h as i64 * 3600 + minute as i64 * 60 + second as i64) * 1000 + millis as i64;
    time_ms -= offset_minutes as i64 * 60 * 1000;
    let mut total_days = days;
    while time_ms < 0 {
        time_ms += 86400000;
        total_days -= 1;
    }
    while time_ms >= 86400000 {
        time_ms -= 86400000;
        total_days += 1;
    }
    Some(total_days * 86400000 + time_ms)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LatestRunTimes {
    pub requested_at: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettledThreadTimestampInput {
    pub id: String,
    pub settled_at: Option<String>,
    pub latest_user_message_at: Option<String>,
    pub latest_run: Option<LatestRunTimes>,
    pub updated_at: String,
}

pub fn resolve_settled_thread_timestamp(thread: &SettledThreadTimestampInput) -> Option<String> {
    if let Some(ref s) = thread.settled_at
        && to_sortable_timestamp(Some(s)).is_some()
    {
        return Some(s.clone());
    }
    resolve_thread_activity_timestamp(thread)
}

pub fn resolve_thread_activity_timestamp(thread: &SettledThreadTimestampInput) -> Option<String> {
    let mut latest: Option<String> = None;
    let mut latest_ms: i64 = i64::MIN;
    let candidates: Vec<Option<String>> = vec![
        thread.latest_user_message_at.clone(),
        thread
            .latest_run
            .as_ref()
            .and_then(|r| r.requested_at.clone()),
        thread
            .latest_run
            .as_ref()
            .and_then(|r| r.started_at.clone()),
        thread
            .latest_run
            .as_ref()
            .and_then(|r| r.completed_at.clone()),
    ];
    for ref cand_str in candidates.into_iter().flatten() {
        if let Some(ms) = to_sortable_timestamp(Some(cand_str))
            && ms > latest_ms
        {
            latest_ms = ms;
            latest = Some(cand_str.clone());
        }
    }
    if let Some(l) = latest {
        return Some(l);
    }
    if to_sortable_timestamp(Some(&thread.updated_at)).is_some() {
        return Some(thread.updated_at.clone());
    }
    None
}

pub fn sort_settled_threads<T>(
    threads: &[T],
    input: impl Fn(&T) -> &SettledThreadTimestampInput,
) -> Vec<&T> {
    let mut indexed: Vec<(&T, i64, String)> = threads
        .iter()
        .map(|t| {
            let inp = input(t);
            let ts_str = resolve_settled_thread_timestamp(inp);
            let ms = ts_str
                .as_deref()
                .and_then(|s| to_sortable_timestamp(Some(s)))
                .unwrap_or(0);
            (t, ms, inp.id.clone())
        })
        .collect();
    indexed.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| js_string_cmp(&a.2, &b.2)));
    indexed.into_iter().map(|(t, _, _)| t).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadSortMessage {
    pub created_at: String,
    pub role: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadSortInput {
    pub id: String,
    pub created_at: String,
    pub updated_at: String,
    pub latest_user_message_at: Option<String>,
    pub latest_user_authored_message_at: Option<Option<String>>,
    pub messages: Vec<ThreadSortMessage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarThreadSortOrder {
    UpdatedAt,
    CreatedAt,
}

fn get_first_sortable_timestamp(values: &[Option<String>]) -> Option<i64> {
    for v in values {
        if let Some(s) = v
            && let Some(ms) = to_sortable_timestamp(Some(s))
        {
            return Some(ms);
        }
    }
    None
}

fn get_latest_user_message_timestamp(thread: &ThreadSortInput) -> Option<i64> {
    if let Some(ref outer) = thread.latest_user_authored_message_at {
        let first = get_first_sortable_timestamp(&[
            outer.clone(),
            Some(thread.created_at.clone()),
            Some(thread.updated_at.clone()),
        ]);
        return first;
    }
    if let Some(ref lum) = thread.latest_user_message_at
        && !lum.is_empty()
        && let Some(ms) = to_sortable_timestamp(Some(lum))
    {
        return Some(ms);
    }
    let mut latest: Option<i64> = None;
    for msg in &thread.messages {
        if msg.role != "user" {
            continue;
        }
        if let Some(ms) = to_sortable_timestamp(Some(&msg.created_at)) {
            latest = Some(match latest {
                Some(cur) => cur.max(ms),
                None => ms,
            });
        }
    }
    if latest.is_some() {
        return latest;
    }
    get_first_sortable_timestamp(&[
        Some(thread.updated_at.clone()),
        Some(thread.created_at.clone()),
    ])
}

pub fn get_thread_sort_timestamp(
    thread: &ThreadSortInput,
    sort_order: SidebarThreadSortOrder,
) -> Option<i64> {
    match sort_order {
        SidebarThreadSortOrder::CreatedAt => get_first_sortable_timestamp(&[
            Some(thread.created_at.clone()),
            Some(thread.updated_at.clone()),
        ]),
        SidebarThreadSortOrder::UpdatedAt => get_latest_user_message_timestamp(thread),
    }
}

pub fn sort_threads<T>(
    threads: &[T],
    input: impl Fn(&T) -> &ThreadSortInput,
    sort_order: SidebarThreadSortOrder,
) -> Vec<&T> {
    if threads.len() < 2 {
        return threads.iter().collect();
    }
    let mut indexed: Vec<(&T, Option<i64>, String)> = threads
        .iter()
        .map(|t| {
            let inp = input(t);
            let ts = get_thread_sort_timestamp(inp, sort_order);
            (t, ts, inp.id.clone())
        })
        .collect();
    indexed.sort_by(|a, b| match (a.1, b.1) {
        (Some(av), Some(bv)) => {
            if av == bv {
                js_string_cmp(&b.2, &a.2)
            } else {
                bv.cmp(&av)
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => js_string_cmp(&b.2, &a.2),
    });
    indexed.into_iter().map(|(t, _, _)| t).collect()
}

pub fn get_latest_thread_for_project<'a, T>(
    threads: &'a [T],
    input: impl Fn(&T) -> &ThreadSortInput,
    project: impl Fn(&T) -> (&'a str, Option<&'a str>),
    project_id: &str,
    sort_order: SidebarThreadSortOrder,
) -> Option<&'a T> {
    let mut latest: Option<&'a T> = None;
    let mut latest_ts: Option<i64> = None;
    let mut latest_id: String = String::new();
    let mut best_set = false;
    for t in threads {
        let (pid, archived) = project(t);
        if pid != project_id || archived.is_some() {
            continue;
        }
        let ts = get_thread_sort_timestamp(input(t), sort_order);
        if !best_set {
            latest = Some(t);
            latest_ts = ts;
            latest_id = input(t).id.clone();
            best_set = true;
            continue;
        }
        let replace = match (ts, latest_ts) {
            (None, None) => js_string_cmp(&input(t).id, &latest_id) == Ordering::Greater,
            (Some(a), Some(b)) => {
                if a > b {
                    true
                } else if a == b {
                    js_string_cmp(&input(t).id, &latest_id) == Ordering::Greater
                } else {
                    false
                }
            }
            (Some(_), None) => true,
            (None, Some(_)) => false,
        };
        if replace {
            latest = Some(t);
            latest_ts = ts;
            latest_id = input(t).id.clone();
        }
    }
    latest
}

pub fn js_string_cmp(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn settled_default() -> SettledThreadTimestampInput {
        SettledThreadTimestampInput {
            id: "id".to_owned(),
            settled_at: None,
            latest_user_message_at: None,
            latest_run: None,
            updated_at: "2026-03-09T09:00:00.000Z".to_owned(),
        }
    }

    #[test]
    fn to_sortable() {
        assert_eq!(to_sortable_timestamp(None), None);
        assert_eq!(to_sortable_timestamp(Some("")), None);
        assert_eq!(
            to_sortable_timestamp(Some("2026-03-09T10:00:00.000Z")),
            Some(1773050400000)
        );
        assert_eq!(
            to_sortable_timestamp(Some("2026-03-09T10:00:00.5Z")),
            Some(1773050400500)
        );
        assert_eq!(
            to_sortable_timestamp(Some("2026-03-09T10:00:00.1234567Z")),
            Some(1773050400123)
        );
        assert_eq!(
            to_sortable_timestamp(Some("2026-03-09T10:00Z")),
            Some(1773050400000)
        );
        assert_eq!(
            to_sortable_timestamp(Some("2026-03-09T10:00:00+07:00")),
            Some(1773025200000)
        );
        assert_eq!(
            to_sortable_timestamp(Some("2026-03-09t10:00:00z")),
            Some(1773050400000)
        );
        assert_eq!(
            to_sortable_timestamp(Some("2026-02-30T00:00:00Z")),
            Some(1772409600000)
        );
        assert_eq!(
            to_sortable_timestamp(Some("2026-03-09T24:00:00Z")),
            Some(1773100800000)
        );
        assert_eq!(to_sortable_timestamp(Some("2026-03-09T24:00:01Z")), None);
        assert_eq!(to_sortable_timestamp(Some("2026-13-01T00:00:00Z")), None);
        assert_eq!(
            to_sortable_timestamp(Some("1969-12-31T23:59:59.999Z")),
            Some(-1)
        );
        assert_eq!(
            to_sortable_timestamp(Some("1970-01-01T00:00:00.000Z")),
            Some(0)
        );
        assert_eq!(to_sortable_timestamp(Some("invalid")), None);
    }

    #[test]
    fn resolve_settled() {
        let mut s = settled_default();
        s.settled_at = Some("2026-03-09T10:00:00.000Z".to_owned());
        s.latest_user_message_at = Some("2026-03-09T11:00:00.000Z".to_owned());
        s.updated_at = "2026-03-09T12:00:00.000Z".to_owned();
        assert_eq!(
            resolve_settled_thread_timestamp(&s),
            Some("2026-03-09T10:00:00.000Z".to_owned())
        );
        s.settled_at = Some("invalid".to_owned());
        assert_eq!(
            resolve_settled_thread_timestamp(&s),
            Some("2026-03-09T11:00:00.000Z".to_owned())
        );
        s.settled_at = None;
        s.latest_user_message_at = None;
        s.latest_run = None;
        s.updated_at = "2026-03-09T12:00:00.000Z".to_owned();
        assert_eq!(
            resolve_settled_thread_timestamp(&s),
            Some("2026-03-09T12:00:00.000Z".to_owned())
        );
    }

    #[test]
    fn resolve_activity() {
        let mut s = settled_default();
        s.latest_user_message_at = Some("2026-03-09T10:00:00.000Z".to_owned());
        s.latest_run = Some(LatestRunTimes {
            requested_at: Some("2026-03-09T09:00:00.000Z".to_owned()),
            started_at: Some("2026-03-09T11:00:00.000Z".to_owned()),
            completed_at: None,
        });
        s.updated_at = "2026-03-09T12:00:00.000Z".to_owned();
        assert_eq!(
            resolve_thread_activity_timestamp(&s),
            Some("2026-03-09T11:00:00.000Z".to_owned())
        );
        s.latest_user_message_at = Some("bad".to_owned());
        s.latest_run = Some(LatestRunTimes {
            requested_at: None,
            started_at: Some("bad".to_owned()),
            completed_at: None,
        });
        assert_eq!(
            resolve_thread_activity_timestamp(&s),
            Some("2026-03-09T12:00:00.000Z".to_owned())
        );
        s.latest_user_message_at = None;
        s.latest_run = None;
        s.updated_at = "bad".to_owned();
        assert_eq!(resolve_thread_activity_timestamp(&s), None);
        s.latest_user_message_at = Some("2026-03-09T11:00:00.000+01:00".to_owned());
        s.latest_run = Some(LatestRunTimes {
            requested_at: Some("2026-03-09T10:00:00.000Z".to_owned()),
            started_at: None,
            completed_at: None,
        });
        s.updated_at = "x".to_owned();
        assert_eq!(
            resolve_thread_activity_timestamp(&s),
            Some("2026-03-09T11:00:00.000+01:00".to_owned())
        );
    }

    #[test]
    fn sort_settled() {
        let threads = vec![
            SettledThreadTimestampInput {
                id: "message-only".to_owned(),
                settled_at: None,
                latest_user_message_at: Some("2026-03-09T10:04:00.000Z".to_owned()),
                latest_run: None,
                updated_at: "2026-03-09T09:00:00.000Z".to_owned(),
            },
            SettledThreadTimestampInput {
                id: "completed-later".to_owned(),
                settled_at: None,
                latest_user_message_at: Some("2026-03-09T10:00:00.000Z".to_owned()),
                latest_run: Some(LatestRunTimes {
                    requested_at: Some("2026-03-09T10:00:00.000Z".to_owned()),
                    started_at: Some("2026-03-09T10:00:00.000Z".to_owned()),
                    completed_at: Some("2026-03-09T10:30:00.000Z".to_owned()),
                }),
                updated_at: "2026-03-09T09:00:00.000Z".to_owned(),
            },
        ];
        let sorted = sort_settled_threads(&threads, |t| t);
        assert_eq!(
            sorted.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["completed-later", "message-only"]
        );
        let threads = vec![
            SettledThreadTimestampInput {
                id: "b".to_owned(),
                settled_at: Some("2026-03-09T10:00:00.000Z".to_owned()),
                latest_user_message_at: None,
                latest_run: None,
                updated_at: "2026-03-09T09:00:00.000Z".to_owned(),
            },
            SettledThreadTimestampInput {
                id: "a".to_owned(),
                settled_at: Some("2026-03-09T10:00:00.000Z".to_owned()),
                latest_user_message_at: None,
                latest_run: None,
                updated_at: "2026-03-09T09:00:00.000Z".to_owned(),
            },
        ];
        let sorted = sort_settled_threads(&threads, |t| t);
        assert_eq!(
            sorted.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        let input = vec![
            SettledThreadTimestampInput {
                id: "b".to_owned(),
                settled_at: None,
                latest_user_message_at: None,
                latest_run: None,
                updated_at: "bad".to_owned(),
            },
            SettledThreadTimestampInput {
                id: "B".to_owned(),
                settled_at: None,
                latest_user_message_at: None,
                latest_run: None,
                updated_at: "bad".to_owned(),
            },
            SettledThreadTimestampInput {
                id: "none".to_owned(),
                settled_at: None,
                latest_user_message_at: None,
                latest_run: None,
                updated_at: "bad".to_owned(),
            },
            SettledThreadTimestampInput {
                id: "a".to_owned(),
                settled_at: Some("2026-03-09T10:00:00.000Z".to_owned()),
                latest_user_message_at: None,
                latest_run: None,
                updated_at: "2026-03-09T09:00:00.000Z".to_owned(),
            },
        ];
        let sorted = sort_settled_threads(&input, |t| t);
        assert_eq!(
            sorted.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "B", "b", "none"]
        );
    }

    #[test]
    fn sort_threads_both_orders() {
        let make = |id: &str, created: &str, updated: &str| ThreadSortInput {
            id: id.to_owned(),
            created_at: created.to_owned(),
            updated_at: updated.to_owned(),
            latest_user_message_at: None,
            latest_user_authored_message_at: None,
            messages: vec![],
        };
        let threads = vec![
            make("a", "2026-03-09T10:00:00.000Z", "2026-03-09T10:00:00.000Z"),
            make("z", "2026-03-09T10:00:00.000Z", "2026-03-09T10:00:00.000Z"),
            make("invalid-a", "invalid", "invalid"),
            make("invalid-z", "invalid", "invalid"),
        ];
        for order in [
            SidebarThreadSortOrder::CreatedAt,
            SidebarThreadSortOrder::UpdatedAt,
        ] {
            let sorted = sort_threads(&threads, |t| t, order);
            assert_eq!(
                sorted.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
                vec!["z", "a", "invalid-z", "invalid-a"]
            );
            assert!(std::ptr::eq(sorted[0] as *const _, &threads[1] as *const _));
        }
    }

    #[test]
    fn sort_threads_fallback() {
        let threads = vec![
            ThreadSortInput {
                id: "thread-1".to_owned(),
                created_at: "2026-03-09T10:00:00.000Z".to_owned(),
                updated_at: "2026-03-09T10:05:00.000Z".to_owned(),
                latest_user_message_at: Some("not-a-date".to_owned()),
                latest_user_authored_message_at: None,
                messages: vec![],
            },
            ThreadSortInput {
                id: "thread-2".to_owned(),
                created_at: "invalid-created-at".to_owned(),
                updated_at: "invalid-updated-at".to_owned(),
                latest_user_message_at: Some("still-not-a-date".to_owned()),
                latest_user_authored_message_at: None,
                messages: vec![],
            },
            ThreadSortInput {
                id: "thread-3".to_owned(),
                created_at: "2026-03-09T10:06:00.000Z".to_owned(),
                updated_at: "invalid-updated-at".to_owned(),
                latest_user_message_at: Some("invalid-latest-user-message-at".to_owned()),
                latest_user_authored_message_at: None,
                messages: vec![],
            },
        ];
        let sorted = sort_threads(&threads, |t| t, SidebarThreadSortOrder::UpdatedAt);
        assert_eq!(
            sorted.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["thread-3", "thread-1", "thread-2"]
        );
    }

    #[test]
    fn sort_threads_latest_valid_user_message() {
        let threads = vec![
            ThreadSortInput {
                id: "thread-1".to_owned(),
                created_at: "2026-03-09T10:00:00.000Z".to_owned(),
                updated_at: "2026-03-09T10:00:00.000Z".to_owned(),
                latest_user_message_at: Some("invalid-latest-user-message-at".to_owned()),
                latest_user_authored_message_at: None,
                messages: vec![
                    ThreadSortMessage {
                        created_at: "2026-03-09T10:05:00.000Z".to_owned(),
                        role: "user".to_owned(),
                    },
                    ThreadSortMessage {
                        created_at: "2026-03-09T10:30:00.000Z".to_owned(),
                        role: "assistant".to_owned(),
                    },
                    ThreadSortMessage {
                        created_at: "2026-03-09T10:20:00.000Z".to_owned(),
                        role: "user".to_owned(),
                    },
                ],
            },
            ThreadSortInput {
                id: "thread-2".to_owned(),
                created_at: "2026-03-09T10:15:00.000Z".to_owned(),
                updated_at: "2026-03-09T10:15:00.000Z".to_owned(),
                latest_user_message_at: None,
                latest_user_authored_message_at: None,
                messages: vec![],
            },
        ];
        let sorted = sort_threads(&threads, |t| t, SidebarThreadSortOrder::UpdatedAt);
        assert_eq!(
            sorted.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["thread-1", "thread-2"]
        );
    }

    #[test]
    fn sort_threads_user_authored() {
        let threads = vec![
            ThreadSortInput {
                id: "agent-posted".to_owned(),
                created_at: "2026-03-09T10:00:00.000Z".to_owned(),
                updated_at: "2026-03-09T10:00:00.000Z".to_owned(),
                latest_user_message_at: Some("2026-03-09T10:30:00.000Z".to_owned()),
                latest_user_authored_message_at: Some(Some("2026-03-09T10:00:00.000Z".to_owned())),
                messages: vec![],
            },
            ThreadSortInput {
                id: "user-wrote".to_owned(),
                created_at: "2026-03-09T10:00:00.000Z".to_owned(),
                updated_at: "2026-03-09T10:00:00.000Z".to_owned(),
                latest_user_message_at: Some("2026-03-09T10:10:00.000Z".to_owned()),
                latest_user_authored_message_at: Some(Some("2026-03-09T10:10:00.000Z".to_owned())),
                messages: vec![],
            },
        ];
        let sorted = sort_threads(&threads, |t| t, SidebarThreadSortOrder::UpdatedAt);
        assert_eq!(
            sorted.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["user-wrote", "agent-posted"]
        );
    }

    #[test]
    fn utf16_order() {
        let threads = vec![
            ThreadSortInput {
                id: "\u{FF61}".to_owned(),
                created_at: "2026-03-09T10:00:00.000Z".to_owned(),
                updated_at: "2026-03-09T10:00:00.000Z".to_owned(),
                latest_user_message_at: None,
                latest_user_authored_message_at: None,
                messages: vec![],
            },
            ThreadSortInput {
                id: "\u{1F600}".to_owned(),
                created_at: "2026-03-09T10:00:00.000Z".to_owned(),
                updated_at: "2026-03-09T10:00:00.000Z".to_owned(),
                latest_user_message_at: None,
                latest_user_authored_message_at: None,
                messages: vec![],
            },
        ];
        let sorted = sort_threads(&threads, |t| t, SidebarThreadSortOrder::CreatedAt);
        assert_eq!(sorted[0].id, "\u{FF61}");
    }

    #[test]
    fn get_thread_sort_timestamp_cases() {
        assert_eq!(
            get_thread_sort_timestamp(
                &ThreadSortInput {
                    id: "x".to_owned(),
                    created_at: "bad".to_owned(),
                    updated_at: "2026-03-09T11:00:00.000Z".to_owned(),
                    latest_user_message_at: None,
                    latest_user_authored_message_at: None,
                    messages: vec![],
                },
                SidebarThreadSortOrder::CreatedAt
            ),
            Some(1773054000000)
        );
        assert_eq!(
            get_thread_sort_timestamp(
                &ThreadSortInput {
                    id: "x".to_owned(),
                    created_at: "bad".to_owned(),
                    updated_at: "bad".to_owned(),
                    latest_user_message_at: None,
                    latest_user_authored_message_at: None,
                    messages: vec![],
                },
                SidebarThreadSortOrder::CreatedAt
            ),
            None
        );
        assert_eq!(
            get_thread_sort_timestamp(
                &ThreadSortInput {
                    id: "x".to_owned(),
                    created_at: "2026-03-09T08:00:00.000Z".to_owned(),
                    updated_at: "2026-03-09T09:00:00.000Z".to_owned(),
                    latest_user_message_at: Some("2026-03-09T12:00:00.000Z".to_owned()),
                    latest_user_authored_message_at: Some(None),
                    messages: vec![],
                },
                SidebarThreadSortOrder::UpdatedAt
            ),
            Some(1773043200000)
        );
        assert_eq!(
            get_thread_sort_timestamp(
                &ThreadSortInput {
                    id: "x".to_owned(),
                    created_at: "2026-03-09T08:00:00.000Z".to_owned(),
                    updated_at: "2026-03-09T09:00:00.000Z".to_owned(),
                    latest_user_message_at: Some("2026-03-09T12:00:00.000Z".to_owned()),
                    latest_user_authored_message_at: None,
                    messages: vec![],
                },
                SidebarThreadSortOrder::UpdatedAt
            ),
            Some(1773057600000)
        );
        assert_eq!(
            get_thread_sort_timestamp(
                &ThreadSortInput {
                    id: "x".to_owned(),
                    created_at: "bad".to_owned(),
                    updated_at: "bad".to_owned(),
                    latest_user_message_at: None,
                    latest_user_authored_message_at: Some(Some("bad".to_owned())),
                    messages: vec![],
                },
                SidebarThreadSortOrder::UpdatedAt
            ),
            None
        );
        assert_eq!(
            get_thread_sort_timestamp(
                &ThreadSortInput {
                    id: "x".to_owned(),
                    created_at: "2026-03-09T08:00:00.000Z".to_owned(),
                    updated_at: "2026-03-09T09:00:00.000Z".to_owned(),
                    latest_user_message_at: None,
                    latest_user_authored_message_at: None,
                    messages: vec![],
                },
                SidebarThreadSortOrder::UpdatedAt
            ),
            Some(1773046800000)
        );
    }

    #[test]
    fn latest_thread_for_project() {
        let threads = vec![
            ThreadSortInput {
                id: "a".to_owned(),
                created_at: "2026-03-09T08:00:00.000Z".to_owned(),
                updated_at: "2026-03-09T08:00:00.000Z".to_owned(),
                latest_user_message_at: None,
                latest_user_authored_message_at: None,
                messages: vec![],
            },
            ThreadSortInput {
                id: "c".to_owned(),
                created_at: "2026-03-09T10:00:00.000Z".to_owned(),
                updated_at: "2026-03-09T10:00:00.000Z".to_owned(),
                latest_user_message_at: None,
                latest_user_authored_message_at: None,
                messages: vec![],
            },
            ThreadSortInput {
                id: "z".to_owned(),
                created_at: "2026-03-09T10:00:00.000Z".to_owned(),
                updated_at: "2026-03-09T10:00:00.000Z".to_owned(),
                latest_user_message_at: None,
                latest_user_authored_message_at: None,
                messages: vec![],
            },
            ThreadSortInput {
                id: "y".to_owned(),
                created_at: "2026-03-09T10:00:00.000Z".to_owned(),
                updated_at: "2026-03-09T10:00:00.000Z".to_owned(),
                latest_user_message_at: None,
                latest_user_authored_message_at: None,
                messages: vec![],
            },
            ThreadSortInput {
                id: "b".to_owned(),
                created_at: "2026-03-09T08:00:00.000Z".to_owned(),
                updated_at: "2026-03-09T08:00:00.000Z".to_owned(),
                latest_user_message_at: Some("2026-03-09T09:00:00.000Z".to_owned()),
                latest_user_authored_message_at: None,
                messages: vec![],
            },
        ];
        let project = |t: &ThreadSortInput| -> (&str, Option<&str>) {
            match t.id.as_str() {
                "a" => ("p", None),
                "c" => ("p", None),
                "z" => ("p", Some("2026")),
                "y" => ("q", None),
                "b" => ("p", None),
                _ => ("x", None),
            }
        };
        let latest = get_latest_thread_for_project(
            &threads,
            |t| t,
            project,
            "p",
            SidebarThreadSortOrder::UpdatedAt,
        );
        assert_eq!(latest.unwrap().id, "c");
        let none = get_latest_thread_for_project(
            &threads,
            |t| t,
            project,
            "none",
            SidebarThreadSortOrder::UpdatedAt,
        );
        assert!(none.is_none());
        let single = vec![ThreadSortInput {
            id: "b".to_owned(),
            created_at: "bad".to_owned(),
            updated_at: "bad".to_owned(),
            latest_user_message_at: None,
            latest_user_authored_message_at: None,
            messages: vec![],
        }];
        let latest = get_latest_thread_for_project(
            &single,
            |t| t,
            |_| ("p", None),
            "p",
            SidebarThreadSortOrder::CreatedAt,
        );
        assert_eq!(latest.unwrap().id, "b");
    }
}
