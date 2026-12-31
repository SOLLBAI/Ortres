use core::prelude::v1::test;

use super::*;

/// 14 September 2026, 14:30 UTC.
const NOW: i64 = 1_789_396_200_000;

#[test]
fn a_date_and_time_has_to_be_real_and_ahead() {
    for (date, time) in [
        ("2026-09-14", "14:30"),
        ("2026-09-13", "18:00"),
        ("2026-02-30", "09:00"),
        ("2026-09-15", "24:00"),
        ("", "09:00"),
    ] {
        let input = Input::Date {
            date: date.into(),
            time: time.into(),
        };
        assert_eq!(resolve_custom_snooze(&input, NOW, 0), None, "{date} {time}");
    }
    let input = Input::Date {
        date: "2026-09-14".into(),
        time: "14:31".into(),
    };
    assert_eq!(
        resolve_custom_snooze(&input, NOW, 0).as_deref(),
        Some("2026-09-14T14:31:00.000Z")
    );
}

#[test]
fn duration_units_and_invalid_amounts() {
    for (unit, amount, elapse) in [
        (Unit::Minutes, "45", 45 * MINUTE_MS),
        (Unit::Hours, "1.5", 90 * MINUTE_MS),
        (Unit::Days, "2", 48 * HOUR_MS),
    ] {
        let input = Input::Duration {
            amount: amount.into(),
            unit,
        };
        let wake = resolve_custom_snooze(&input, NOW, 0);
        assert_eq!(wake, Some(iso_from_ms(NOW + elapse)));
    }
    for amount in ["0", "NaN", "-1", "", "1e300"] {
        let input = Input::Duration {
            amount: amount.into(),
            unit: Unit::Hours,
        };
        assert_eq!(resolve_custom_snooze(&input, NOW, 0), None, "{amount}");
    }
}

#[test]
fn the_local_clock_follows_the_offset() {
    assert_eq!(local_snooze_date(NOW, 330), "2026-09-14");
    assert_eq!(local_snooze_time(NOW, 330), "20:00");
    let input = Input::Date {
        date: "2026-09-15".into(),
        time: "09:00".into(),
    };
    assert_eq!(
        resolve_custom_snooze(&input, NOW, 330).as_deref(),
        Some("2026-09-15T03:30:00.000Z")
    );
}

#[test]
fn the_calendar_starts_on_sunday_and_shuts_the_past() {
    // September 2026 starts on a Tuesday.
    let days = calendar_days(2026, 9, "2026-09-14");
    assert_eq!(days.len(), 2 + 30);
    assert_eq!(days[1], CalendarDay::Blank);
    let shut = days
        .iter()
        .filter(|day| matches!(day, CalendarDay::Day { disabled: true, .. }));
    assert_eq!(shut.count(), 13);
    assert_eq!(shift_month((2026, 12), 1), (2027, 1));
    assert_eq!(shift_month((2027, 1), -1), (2026, 12));
}

#[test]
fn the_amount_never_goes_below_zero() {
    assert_eq!(step_amount("2", 1.0), "3");
    assert_eq!(step_amount("0.5", -1.0), "0");
    assert_eq!(step_amount("soon", 1.0), "1");
}
