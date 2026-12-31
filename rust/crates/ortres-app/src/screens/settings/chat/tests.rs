#![allow(clippy::unwrap_used)]

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

// `gpui_kit::*` brings its own `test` macro.
use core::prelude::v1::test;
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};

use super::snooze::{MOST_MINUTES, menu_line, preview, read, read_time, split, wake, write};
use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};

/// Monday 2024-01-01, 10:00.
const NOW: i64 = 19_723 * 24 * 60 + 600;
const DAY: i64 = 24 * 60;

fn at(day: &str, time: i64) -> Preset {
    let day = copy::DAYS.iter().position(|(key, _)| *key == day).unwrap();
    Preset::At { day, time }
}

fn after(minutes: i64) -> Preset {
    Preset::After { minutes }
}

fn words(preset: Preset, now: i64) -> Option<(String, String)> {
    wake(preset, now, false).map(|wake| (wake.label, wake.when))
}

#[test]
fn an_option_says_when_it_wakes() {
    let said = |preset, now, label: &str, when: &str| {
        assert_eq!(words(preset, now), Some((label.into(), when.into())));
    };
    said(after(60), NOW, "In 1 hour", "11:00");
    said(after(90), NOW, "In 90 minutes", "11:30");
    said(after(DAY), NOW, "In 1 day", "Tue 10:00");
    said(at("today", 18 * 60), NOW, "This evening", "18:00");
    said(at("today", 15 * 60), NOW, "This afternoon", "15:00");
    said(at("today", 9 * 60), NOW - 120, "This morning", "09:00");
    said(at("tomorrow", 540), NOW, "Tomorrow", "09:00");
    said(at("tuesday", 540), NOW, "Tomorrow", "09:00");
    said(at("monday", 540), NOW, "Next week", "Mon 09:00");
    said(at("sunday", 540), NOW, "Sunday", "09:00");
    said(at("tuesday", 540), NOW + DAY, "Next Tuesday", "09:00");
    assert_eq!(words(at("today", 600), NOW), None);
    let evening = wake(at("today", 18 * 60 + 5), NOW, true).unwrap();
    assert_eq!(evening.when, "6:05 PM");
}

#[test]
fn a_row_says_why_the_menu_leaves_it_out() {
    let shown = |presets: &[Preset], index| preview(presets, index, NOW, false).map(|it| it.label);
    assert_eq!(shown(&[at("today", 540)], 0), Err(copy::PASSED_TODAY));
    assert_eq!(shown(&[after(60), after(60)], 1), Err(copy::DUPLICATE));
    let same_time = [after(60), at("today", 11 * 60)];
    assert_eq!(shown(&same_time, 1), Err(copy::SAME_TIME));
    assert_eq!(menu_line(&same_time, NOW, false), "Menu now: In 1 hour");
    let evenings = [at("today", 19 * 60), at("today", 18 * 60)];
    assert_eq!(
        menu_line(&evenings, NOW, false),
        "Menu now: This evening 18:00 · This evening 19:00"
    );
    assert_eq!(menu_line(&[], NOW, false), copy::ONLY_CUSTOM);
}

#[test]
fn options_are_written_as_the_settings_hold_them() {
    assert_eq!(read(&write(&DEFAULTS)), DEFAULTS);
    assert_eq!(read(&Value::Null), DEFAULTS);
    assert_eq!(write(&[at("friday", 65)])[0]["time"], "01:05");
    let unknown = json!([{ "kind": "at", "day": "someday", "time": "09:00" }]);
    assert!(read(&unknown).is_empty());
    let times = ["9:00", "24:00", "09:60", "09:5", "+9:00", "0900"].map(read_time);
    assert_eq!(times, [Some(540), None, None, None, None, None]);
    assert_eq!(
        [split(DAY), split(120), split(90)],
        [(1, 2), (2, 1), (90, 0)]
    );
}

#[test]
fn an_edit_survives_the_echo_of_an_earlier_one() {
    let mut editor = Editor::default();
    editor.sync(DEFAULTS.to_vec(), NOW);
    assert!(editor.add());
    let first = read(&editor.sent());
    assert_eq!(first[5], after(30));
    editor.rows[0].set_amount(2, 1);
    let second = read(&editor.sent());
    editor.sync(first, NOW);
    assert_eq!(editor.presets(), second);
    editor.sync(vec![after(5)], NOW);
    assert_eq!(editor.presets(), [after(5)]);
    editor.fail();
    editor.sync(DEFAULTS.to_vec(), NOW);
    assert_eq!(editor.presets(), DEFAULTS);
}

#[test]
fn rows_sort_by_wake_and_keep_what_the_other_kind_held() {
    let mut editor = Editor::default();
    editor.sync(vec![at("today", 540), after(60), after(5)], NOW);
    assert_eq!(editor.presets(), [after(5), after(60), at("today", 540)]);
    let row = &mut editor.rows[0];
    row.set_when(Some(6));
    assert_eq!(row.preset, at("friday", 540));
    row.set_when(None);
    assert_eq!(row.preset, after(5));
    row.set_amount(i64::MAX, 1);
    assert_eq!(row.preset, after(MOST_MINUTES));
    row.set_amount(0, 0);
    assert_eq!(row.amount(), (1, 0));
    while editor.add() {}
    assert_eq!(editor.rows.len(), MOST_PRESETS);
}

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

struct Recorded {
    config: Arc<Value>,
    calls: Mutex<Vec<(String, Value)>>,
}

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(self.config.clone())
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async { Ok(json!({})) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

#[gpui_kit::test]
fn a_changed_snooze_option_is_sent_once_with_the_others(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let recorded: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let server = Arc::new(Recorded {
        config: Arc::new(recorded["config"].clone()),
        calls: Mutex::new(Vec::new()),
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::with_data(Arc::new(data)));
    });
    let (screen, window) =
        cx.add_window_view(|window, cx| ChatScreen::new(Panel::Threads, window, cx));
    window.run_until_parked();
    screen.update_in(window, |screen, _, cx| {
        // The rows are in the order they wake, which depends on the hour of the day.
        let hour = screen.snooze.rows.iter().find(|it| it.preset == after(60));
        let key = hour.unwrap().key;
        screen.edit_snooze(key, cx, |row| row.set_amount(2, 1));
        screen.edit_snooze(key, cx, |row| row.set_amount(2, 1));
    });
    window.run_until_parked();
    let calls = server.calls.lock().unwrap();
    let sent: Vec<_> = calls
        .iter()
        .filter(|(method, _)| method == "server.updateSettings")
        .collect();
    assert_eq!(sent.len(), 1);
    let presets = read(&sent[0].1["patch"][SNOOZE]);
    assert_eq!(presets.len(), 6);
    assert!(presets.contains(&after(120)) && !presets.contains(&after(60)));
}
