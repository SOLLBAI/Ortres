#![allow(dead_code)]

use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan, ZonedDateTime, civil};
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

const MIN_SCHEDULED_TASK_INTERVAL_MS: i64 = 60_000;

pub const MINUTE_MS: i64 = 60_000;
pub const MISSED_FIXED_TIME_GRACE_MS: i64 = 10 * MINUTE_MS;

/// `DateTime`: epoch milliseconds. The zone a fixed time is read in is passed alongside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DateTime(pub i64);

/// `ScheduledTaskSchedule` from `@ortres/contracts`. Field order is the order Node writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduledTaskSchedule {
    Interval {
        #[serde(rename = "everyMs")]
        every_ms: i64,
    },
    FixedTime {
        #[serde(rename = "timeOfDay")]
        time_of_day: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        weekdays: Option<Vec<i64>>,
    },
    Once {
        #[serde(rename = "runAt")]
        run_at: String,
    },
    Webhook {
        signature: Option<WebhookSignature>,
        /// Absent and `null` differ in the stored JSON.
        #[serde(
            rename = "maxDeliveryAgeMinutes",
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        max_delivery_age_minutes: Option<Option<i64>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dedupe: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filters: Option<Vec<Value>>,
    },
}

/// `ScheduledTaskWebhookSignature`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookSignature {
    pub header: String,
    pub encoding: String,
    pub prefix: String,
}

fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Option<i64>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

pub fn parse_time_of_day(value: &str) -> Option<(i64, i64)> {
    let bytes = js_trim(value).as_bytes();
    let digits = |part: &[u8]| {
        part.iter().all(u8::is_ascii_digit).then(|| {
            part.iter()
                .fold(0, |all, byte| all * 10 + i64::from(byte - b'0'))
        })
    };
    let (hour, rest) = match bytes {
        [_, b':', ..] => bytes.split_at(1),
        [_, _, b':', ..] => bytes.split_at(2),
        _ => return None,
    };
    let minute = rest.get(1..).filter(|minute| minute.len() == 2)?;
    let (hour, minute) = (digits(hour)?, digits(minute)?);
    (hour <= 23 && minute <= 59).then_some((hour, minute))
}

/// Effect's `compatible` disambiguation: a skipped wall time moves forward by the gap, a repeated
/// one takes its first occurrence.
fn instant(wall: civil::DateTime, zone: &TimeZone) -> Option<ZonedDateTime> {
    zone.to_ambiguous_zoned_datetime(wall).compatible().ok()
}

/// The next `time_of_day` after `from` on one of `weekdays`, at most a week ahead.
fn next_fixed_time(
    (hour, minute): (i64, i64),
    weekdays: Option<&[i64]>,
    from: DateTime,
    zone: &TimeZone,
) -> Option<DateTime> {
    let from_wall = Timestamp::from_millisecond(from.0)
        .ok()?
        .to_zoned_datetime(zone.clone())
        .datetime();
    let time = civil::Time::new(i8::try_from(hour).ok()?, i8::try_from(minute).ok()?, 0, 0).ok()?;
    for offset in 0..=7 {
        // Two steps as in TypeScript: add the days, then set the clock on the day that gives.
        let day = instant(from_wall.checked_add(offset.days()).ok()?, zone)?;
        let candidate = instant(day.date().to_datetime(time), zone)?;
        let millis = candidate.timestamp().as_millisecond();
        if millis <= from.0 {
            continue;
        }
        let week_day = i64::from(candidate.weekday().to_sunday_zero_offset());
        if weekdays.is_some_and(|days| !days.contains(&week_day)) {
            continue;
        }
        return Some(DateTime(millis));
    }
    None
}

pub fn next_scheduled_run_at(
    schedule: &ScheduledTaskSchedule,
    from: DateTime,
    zone: &TimeZone,
) -> Option<DateTime> {
    match schedule {
        ScheduledTaskSchedule::Webhook { .. } => None,
        ScheduledTaskSchedule::Once { run_at } => {
            let run_at = date_parse(run_at)?;
            (run_at > from.0).then_some(DateTime(run_at))
        }
        ScheduledTaskSchedule::Interval { every_ms } => Some(DateTime(
            from.0
                .saturating_add((*every_ms).max(MIN_SCHEDULED_TASK_INTERVAL_MS)),
        )),
        ScheduledTaskSchedule::FixedTime {
            time_of_day,
            weekdays,
        } => next_fixed_time(
            parse_time_of_day(time_of_day)?,
            weekdays.as_deref().filter(|days| !days.is_empty()),
            from,
            zone,
        ),
    }
}

pub fn weekday_key(weekdays: Option<&[i64]>) -> String {
    let mut unique = weekdays.unwrap_or(&[]).to_vec();
    unique.sort_unstable();
    unique.dedup();
    if unique.is_empty() || unique.len() == 7 {
        return "daily".to_owned();
    }
    unique
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn same_parsed_instant(a: &str, b: &str) -> bool {
    match (date_parse(a), date_parse(b)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

pub fn is_same_schedule(a: &ScheduledTaskSchedule, b: &ScheduledTaskSchedule) -> bool {
    match a {
        ScheduledTaskSchedule::Interval { every_ms } => {
            matches!(b, ScheduledTaskSchedule::Interval { every_ms: other } if every_ms == other)
        }
        ScheduledTaskSchedule::Webhook { .. } => {
            matches!(b, ScheduledTaskSchedule::Webhook { .. })
        }
        ScheduledTaskSchedule::Once { run_at } => {
            matches!(b, ScheduledTaskSchedule::Once { run_at: other } if same_parsed_instant(run_at, other))
        }
        ScheduledTaskSchedule::FixedTime {
            time_of_day: a_time,
            weekdays: a_weekdays,
        } => {
            let ScheduledTaskSchedule::FixedTime {
                time_of_day: b_time,
                weekdays: b_weekdays,
            } = b
            else {
                return false;
            };
            let Some((a_hour, a_minute)) = parse_time_of_day(a_time) else {
                return false;
            };
            let Some((b_hour, b_minute)) = parse_time_of_day(b_time) else {
                return false;
            };
            a_hour == b_hour
                && a_minute == b_minute
                && weekday_key(a_weekdays.as_deref()) == weekday_key(b_weekdays.as_deref())
        }
    }
}

pub fn is_missed_fixed_time_run(
    schedule: &ScheduledTaskSchedule,
    due_at: DateTime,
    now: DateTime,
) -> bool {
    if !matches!(schedule, ScheduledTaskSchedule::FixedTime { .. }) {
        return false;
    }
    now.0 - due_at.0 > MISSED_FIXED_TIME_GRACE_MS
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn skips_to_the_next_matching_fixed_time_weekday() {
        let schedule = ScheduledTaskSchedule::FixedTime {
            time_of_day: "09:00".to_owned(),
            weekdays: Some(vec![1, 2, 3, 4, 5]),
        };
        let zone = TimeZone::get("America/Los_Angeles").expect("zone");
        let from = DateTime(date_parse("2026-07-03T10:00:00-07:00").expect("instant"));
        let next = next_scheduled_run_at(&schedule, from, &zone).expect("next run");
        assert_eq!(
            Some(next.0),
            date_parse("2026-07-06T09:00:00-07:00"),
            "Monday at nine"
        );
    }

    // Node's `nextScheduledRunAt` in the same zone gives these instants.
    #[test]
    fn follows_the_wall_clock_across_daylight_saving() {
        let zone = TimeZone::get("America/Los_Angeles").expect("zone");
        for (time_of_day, from, expected) in [
            // The hour that does not exist moves forward by the gap.
            (
                "02:30",
                "2026-03-08T00:00:00-08:00",
                "2026-03-08T03:30:00-07:00",
            ),
            // The hour that happens twice runs once, the first time.
            (
                "01:30",
                "2026-11-01T00:00:00-07:00",
                "2026-11-01T01:30:00-07:00",
            ),
            (
                "01:30",
                "2026-11-01T01:30:00-07:00",
                "2026-11-02T01:30:00-08:00",
            ),
            (
                "09:00",
                "2026-10-31T09:00:00-07:00",
                "2026-11-01T09:00:00-08:00",
            ),
        ] {
            let schedule = ScheduledTaskSchedule::FixedTime {
                time_of_day: time_of_day.to_owned(),
                weekdays: None,
            };
            let from = DateTime(date_parse(from).expect("from"));
            assert_eq!(
                next_scheduled_run_at(&schedule, from, &zone).map(|next| next.0),
                date_parse(expected),
                "{time_of_day}"
            );
        }
    }

    #[test]
    fn compares_schedules_structurally() {
        assert!(is_same_schedule(
            &ScheduledTaskSchedule::Once {
                run_at: "2026-11-01T03:00:00-05:00".to_owned(),
            },
            &ScheduledTaskSchedule::Once {
                run_at: "2026-11-01T08:00:00.000Z".to_owned(),
            },
        ));
        assert!(is_same_schedule(
            &ScheduledTaskSchedule::Interval { every_ms: 60_000 },
            &ScheduledTaskSchedule::Interval { every_ms: 60_000 },
        ));
        assert!(!is_same_schedule(
            &ScheduledTaskSchedule::Interval { every_ms: 60_000 },
            &ScheduledTaskSchedule::Interval { every_ms: 30_000 },
        ));
        assert!(is_same_schedule(
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![1, 2]),
            },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![1, 2]),
            },
        ));
        assert!(is_same_schedule(
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![5, 1]),
            },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![1, 5, 5]),
            },
        ));
        assert!(is_same_schedule(
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: None,
            },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![0, 1, 2, 3, 4, 5, 6]),
            },
        ));
        assert!(is_same_schedule(
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![]),
            },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: None,
            },
        ));
        assert!(!is_same_schedule(
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![1, 2]),
            },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![1, 3]),
            },
        ));
        assert!(!is_same_schedule(
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: None,
            },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:30".to_owned(),
                weekdays: None,
            },
        ));
        assert!(!is_same_schedule(
            &ScheduledTaskSchedule::Interval { every_ms: 60_000 },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: None,
            },
        ));
    }
}
