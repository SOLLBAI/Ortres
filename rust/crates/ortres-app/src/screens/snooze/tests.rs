use core::prelude::v1::test;

use super::*;

#[derive(Default)]
struct Calls {
    log: Vec<Callback>,
}

impl Callbacks for Calls {
    fn dispatch(&mut self, callback: Callback) {
        self.log.push(callback);
    }
}

#[test]
fn recorded_now_is_2026_09_14_1430_and_initial_is_one_hour_ahead() {
    let screen = Screen::new(load_fixture());
    assert_eq!(local_snooze_date(screen.fixture.now, 0), "2026-09-14");
    assert_eq!(local_snooze_time(screen.fixture.now, 0), "14:30");
    assert_eq!(screen.date, "2026-09-14");
    assert_eq!(screen.time, "15:30");
    assert_eq!(screen.today(), "2026-09-14");
    assert_eq!(screen.view_state(), ViewState::Ready);
    assert!(screen.can_submit());
}

#[test]
fn invalid_and_non_future_calendar_input_is_rejected() {
    let now = load_fixture().now;
    for (date, time) in [
        ("2026-09-14", "14:30"),
        ("2027-02-29", "09:00"),
        ("2026-09-15", "24:00"),
        ("2026-13-01", "09:00"),
        ("2026-09-31", "09:00"),
    ] {
        let input = Input::Date {
            date: date.into(),
            time: time.into(),
        };
        assert_eq!(resolve_custom_snooze(&input, now, 0), None, "{date} {time}");
    }
    let input = Input::Date {
        date: "2026-09-14".into(),
        time: "14:31".into(),
    };
    assert_eq!(
        resolve_custom_snooze(&input, now, 0).as_deref(),
        Some("2026-09-14T14:31:00.000Z")
    );
}

#[test]
fn duration_units_and_invalid_amounts() {
    let now = load_fixture().now;
    for (unit, amount, elapse) in [
        (Unit::Minutes, "45", 45 * MINUTE_MS),
        (Unit::Hours, "1.5", 90 * MINUTE_MS),
        (Unit::Days, "2", 48 * HOUR_MS),
    ] {
        let input = Input::Duration {
            amount: amount.into(),
            unit,
        };
        let wake = resolve_custom_snooze(&input, now, 0).unwrap();
        assert_eq!(wake, iso_from_ms(now + elapse));
    }
    for amount in ["0", "NaN", "-1", "", "1e300"] {
        let input = Input::Duration {
            amount: amount.into(),
            unit: Unit::Hours,
        };
        assert_eq!(resolve_custom_snooze(&input, now, 0), None, "{amount}");
    }
}

#[test]
fn offset_local_date_and_time_round_trip() {
    let now = load_fixture().now;
    assert_eq!(local_snooze_date(now, 330), "2026-09-14");
    assert_eq!(local_snooze_time(now, 330), "20:00");
    let input = Input::Date {
        date: "2026-09-15".into(),
        time: "09:00".into(),
    };
    let wake = resolve_custom_snooze(&input, now, 330).unwrap();
    assert_eq!(
        local_snooze_date(parse_iso(wake.clone()), 330),
        "2026-09-15"
    );
    assert_eq!(local_snooze_time(parse_iso(wake), 330), "09:00");
}

fn parse_iso(iso: String) -> i64 {
    let date = &iso[0..10];
    let time = &iso[11..16];
    let (y, m, d) = parse_date(date).unwrap();
    let (h, min) = parse_time(time).unwrap();
    days_from_civil(y, m, d) * DAY_MS + (h as i64 * 60 + min as i64) * MINUTE_MS
}

#[test]
fn modes_edit_and_error_copy_match_dialog() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.set_time("14:30".into());
    screen.submit_now(&mut calls);
    assert_eq!(
        screen.error.as_deref(),
        Some("Choose a valid date and time in the future.")
    );
    assert!(calls.log.is_empty());
    screen.set_mode(Mode::Duration);
    assert_eq!(screen.focus, Focus::Amount);
    assert_eq!(screen.amount, "2");
    assert_eq!(screen.unit, Unit::Hours);
    screen.set_amount("0".into());
    screen.submit_now(&mut calls);
    assert_eq!(screen.error.as_deref(), Some("Enter a positive duration."));
    screen.set_amount("2".into());
    screen.step_amount(1.0);
    assert_eq!(screen.amount, "3");
    screen.step_amount(-10.0);
    assert_eq!(screen.amount, "0");
    screen.set_amount("1.5".into());
    screen.submit_now(&mut calls);
    assert_eq!(screen.error, None);
    assert!(matches!(calls.log.last(), Some(Callback::Submit { .. })));
    assert_eq!(screen.fixture.saving, true);
    assert!(!screen.can_submit());
    screen.finish_submit(true, None);
    assert_eq!(screen.fixture.saving, false);
    assert!(screen.error_text().is_none());
    screen.finish_submit(false, None);
    assert_eq!(screen.error_text(), Some("Could not snooze this thread"));
}

#[test]
fn mode_switch_clears_error_and_units_labels() {
    let mut screen = Screen::new(load_fixture());
    screen.error = Some("x".into());
    screen.set_mode(Mode::Duration);
    assert!(screen.error.is_none());
    screen.set_unit(Unit::Minutes);
    assert_eq!(screen.unit, Unit::Minutes);
    screen.set_amount("5".into());
    assert_eq!(screen.amount, "5");
    screen.set_mode(Mode::Date);
    assert_eq!(
        screen.input(),
        Input::Date {
            date: "2026-09-14".into(),
            time: "15:30".into()
        }
    );
    assert_eq!(screen.focus, Focus::Date);
}

#[test]
fn calendar_disables_past_days_and_selection_closes_popover() {
    let mut screen = Screen::new(load_fixture());
    let days = screen.calendar_days();
    let day14 = days
        .iter()
        .find(|d| matches!(d, CalendarDay::Day { date, .. } if date == "2026-09-14"))
        .unwrap();
    assert_eq!(
        day14,
        &CalendarDay::Day {
            day: 14,
            disabled: false,
            selected: true,
            date: "2026-09-14".into()
        }
    );
    let day13 = days
        .iter()
        .find(|d| matches!(d, CalendarDay::Day { date, .. } if date == "2026-09-13"))
        .unwrap();
    assert!(matches!(day13, CalendarDay::Day { disabled: true, .. }));
    screen.toggle_calendar(true);
    assert!(screen.calendar_open);
    screen.set_date("2026-09-13".into());
    assert_eq!(screen.date, "2026-09-14");
    assert!(screen.calendar_open);
    screen.set_date("2026-09-20".into());
    assert_eq!(screen.date, "2026-09-20");
    assert!(!screen.calendar_open);
    screen.calendar_open = true;
    screen.key_escape(&mut Calls::default());
    assert!(!screen.calendar_open);
}

#[test]
fn calendar_month_navigation_and_week_start() {
    let mut screen = Screen::new(load_fixture());
    assert_eq!(screen.calendar_month, (2026, 9));
    screen.move_month(-1);
    assert_eq!(screen.calendar_month, (2026, 9));
    screen.move_month(1);
    assert_eq!(screen.calendar_month, (2026, 10));
    let days = screen.calendar_days();
    assert!(matches!(days[0], CalendarDay::Blank));
    let leading = days
        .iter()
        .take_while(|d| matches!(d, CalendarDay::Blank))
        .count();
    // 2026-10-01 is Thursday; week starts Monday => 3 blanks.
    assert_eq!(leading, 3);
    assert_eq!(days_in_month(2028, 2), 29);
    assert_eq!(days_in_month(2026, 2), 28);
    screen.move_month(4);
    assert_eq!(screen.calendar_month, (2027, 2));
}

#[test]
fn keyboard_focus_cycle_activates_controls() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    assert_eq!(screen.focus, Focus::Date);
    screen.focus_next(1);
    assert_eq!(screen.focus, Focus::Time);
    screen.focus_next(-1);
    screen.focus_next(-1);
    assert_eq!(screen.focus, Focus::ModeDuration);
    screen.focus_next(-1);
    assert_eq!(screen.focus, Focus::ModeDate);
    screen.key_enter(&mut calls);
    assert_eq!(screen.mode, Mode::Date);
    screen.focus = Focus::Cancel;
    screen.key_enter(&mut calls);
    assert_eq!(calls.log, vec![Callback::Cancel]);
    screen.focus = Focus::EditOptions;
    screen.key_enter(&mut calls);
    assert_eq!(calls.log.last(), Some(&Callback::EditOptions));
    screen.focus = Focus::Submit;
    screen.key_enter(&mut calls);
    assert!(
        calls
            .log
            .iter()
            .any(|c| matches!(c, Callback::Submit { .. }))
    );
    let mut calls = Calls::default();
    screen.key_escape(&mut calls);
    assert_eq!(calls.log, vec![Callback::Cancel]);
    screen.close_backdrop(&mut calls);
    assert_eq!(calls.log.last(), Some(&Callback::Close));
}

#[test]
fn states_loading_failed_disconnected_no_permission_and_retry() {
    for (mutate, expected) in [
        (
            Box::new(|f: &mut Fixture| f.connection = "loading".into())
                as Box<dyn Fn(&mut Fixture)>,
            ViewState::Loading,
        ),
        (
            Box::new(|f| f.connection = "disconnected".into()),
            ViewState::Disconnected,
        ),
        (Box::new(|f| f.can_snooze = false), ViewState::NoPermission),
        (
            Box::new(|f| f.connection = "failed".into()),
            ViewState::Failed("Could not snooze this thread".into()),
        ),
    ] {
        let mut fixture = load_fixture();
        mutate(&mut fixture);
        assert_eq!(Screen::new(fixture).view_state(), expected);
    }
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.fixture.connection = "failed".into();
    assert!(!screen.can_submit());
    screen.retry(&mut calls);
    assert!(screen.fixture.error.is_none());
    assert_eq!(calls.log, vec![Callback::Retry]);
}

#[test]
fn iso_format_and_leap_rules() {
    assert_eq!(iso_from_ms(0), "1970-01-01T00:00:00.000Z");
    assert!(is_leap_year(2000));
    assert!(!is_leap_year(1900));
    assert!(parse_time("23:59").is_some());
    assert!(parse_time("24:00").is_none());
    assert!(parse_date("2026-09-14").is_some());
}

#[test]
fn strings_match_web_sources() {
    let checks = [
        ("CustomSnoozeDialog.tsx", "Custom snooze"),
        (
            "CustomSnoozeDialog.tsx",
            "Choose when snoozed threads return to your inbox.",
        ),
        (
            "CustomSnoozeDialog.tsx",
            "Choose a valid date and time in the future.",
        ),
        ("CustomSnoozeDialog.tsx", "Enter a positive duration."),
        ("CustomSnoozeDialog.tsx", "Edit snooze options"),
        ("CustomSnoozeDialog.tsx", "Schedule type"),
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../apps/web/src/components");
    if !root.join("CustomSnoozeDialog.tsx").exists() {
        return;
    }
    for (file, text) in checks {
        let source = std::fs::read_to_string(root.join(file)).unwrap();
        assert!(source.contains(text), "string no longer matches {file}");
    }
}
