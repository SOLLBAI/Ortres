#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use core::prelude::v1::test;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use ortres_client::store::{HistoryReach, ThreadState, ThreadStatus};
use ortres_client::timeline::ToolCallVisibility;
use serde_json::{Value, json};

use super::holding::Reader;
use super::recorded::{NOW, conversation, open_everything, state, thread};
use super::rows::{Author, Edit, NotHeld, RowKind, Rows, TimelineRow};
use super::status::{Instead, instead, syncing, unreachable};
use super::view::{LEAD, TimelineView};
use super::words::I18n;
use crate::theme::Theme;

fn message(index: usize) -> Value {
    let text = format!("m{index} {}", "Words that wrap. ".repeat(1 + index % 30));
    let kind = if index.is_multiple_of(5) {
        "user_message"
    } else {
        "assistant_message"
    };
    json!({"id": format!("i{index}"), "type": kind, "status": "completed", "text": text,
        "inputIntent": "steer"})
}

fn messages(range: std::ops::Range<usize>) -> ThreadState {
    thread(range.map(message).collect())
}

fn sync(rows: &mut Rows, state: &ThreadState) -> Vec<Edit> {
    let projection = state.projection.as_ref().unwrap();
    rows.sync(projection, ToolCallVisibility::ShowAll, None, &I18n)
        .unwrap_or_default()
}

/// Plays the edits on the names of the rows, as the list does on their heights.
fn play(names: &mut Vec<String>, edits: &[Edit], rows: &Rows) {
    for edit in edits {
        if let Edit::Replace(range, count) = edit {
            names.splice(range.clone(), vec!["new".to_owned(); *count]);
        }
    }
    assert_eq!(names.len(), rows.items.len());
    for (name, row) in names.iter_mut().zip(&rows.items) {
        let now = format!("{:?}", row.key);
        assert!(*name == "new" || *name == now, "{name} stands at {now}");
        *name = now;
    }
}

#[test]
fn edits_keep_every_row_that_stays() {
    let mut rows = Rows::default();
    let mut names = Vec::new();
    let all: Vec<Value> = (0..30).map(message).collect();
    let pick = |wanted: &[usize]| thread(wanted.iter().map(|at| all[*at].clone()).collect());
    let steps: [&[usize]; 6] = [
        &[10, 11, 12],
        &[7, 8, 10, 11, 12],
        &[7, 10, 11, 12, 13, 14],
        &[7, 10, 20, 12, 14],
        &[14, 7],
        &[],
    ];
    for wanted in steps {
        let edits = sync(&mut rows, &pick(wanted));
        play(&mut names, &edits, &rows);
    }
}

#[test]
fn a_growing_message_changes_only_its_own_row() {
    let mut rows = Rows::default();
    sync(&mut rows, &messages(1..4));
    let mut items: Vec<Value> = (1..4).map(message).collect();
    items[2]["text"] = "m3 and more".into();
    assert_eq!(sync(&mut rows, &thread(items)), [Edit::Change(2)]);
    // The same thread again.
    let state = messages(1..4);
    sync(&mut rows, &state);
    let projection = state.projection.as_ref().unwrap();
    let again = rows.sync(projection, ToolCallVisibility::ShowAll, None, &I18n);
    assert_eq!(again, None);
}

#[test]
fn a_plan_opens_by_its_plan_id() {
    let mut rows = Rows::default();
    let state = thread(vec![json!({
        "id": "plan-item",
        "type": "proposed_plan",
        "planId": "plan-1",
        "markdown": "# Plan"
    })]);
    sync(&mut rows, &state);
    let at = rows.open_to("plan-1").unwrap().expect("the plan");
    assert!(rows.items[at].is_entry("plan-1"));
}

#[test]
fn a_hidden_step_opens_what_hides_it() {
    let mut rows = Rows::default();
    let state = conversation();
    sync(&mut rows, &state);
    let shown = |rows: &Rows| rows.items.iter().any(|row| *row.key.item == *"s2");
    assert!(!shown(&rows));
    let mut found = Ok(None);
    for _ in 0..4 {
        found = rows.open_to("s2");
        if found != Ok(None) {
            break;
        }
        sync(&mut rows, &state);
    }
    let at = found.unwrap().expect("the step shows");
    assert_eq!(*rows.items[at].key.item, *"s2");
    assert_eq!(rows.open_to("elsewhere"), Err(NotHeld));
}

#[test]
fn the_time_of_work_stands_below_the_message_it_answers() {
    let mut rows = Rows::default();
    sync(&mut rows, &conversation());
    let places: Vec<usize> = (0..rows.items.len())
        .filter(|at| matches!(rows.items[*at].kind, RowKind::Working(_)))
        .collect();
    let [at] = places[..] else {
        panic!("{places:?}");
    };
    assert_eq!(*rows.items[at - 1].key.item, *"u3");
    // 09:20:00
    assert_eq!(rows.items[at].kind, RowKind::Working(Some(NOW - 80_000)));
}

#[test]
fn says_who_wrote_a_message() {
    let user = |more: Value| {
        let mut item = json!({"id": "u", "type": "user_message", "text": "Hello"});
        for (key, value) in more.as_object().unwrap() {
            item[key] = value.clone();
        }
        let row = super::recorded::rows(vec![item]).remove(0);
        let RowKind::User { author, .. } = &row.kind else {
            panic!("{:?}", row.kind);
        };
        (author.clone(), row.text().to_owned())
    };
    let hello = "Hello".to_owned();
    assert_eq!(user(json!({})), (Author::You, hello.clone()));
    let server = json!({"createdBy": "agent", "creationSource": "server"});
    assert_eq!(user(server), (Author::Ortres, hello.clone()));
    let agent = json!({"createdBy": "agent", "senderThreadId": "t2"});
    assert_eq!(
        user(agent),
        (Author::Agent(Some("t2".into())), hello.clone())
    );
    let task = json!({"createdBy": "agent", "scheduledTaskId": "s"});
    assert_eq!(user(task), (Author::Automation, hello));
    let guest = json!({"context": {"guest": {"name": "Ada", "text": "Hi"}}});
    assert_eq!(user(guest), (Author::Guest("Ada".into()), "Hi".into()));
}

#[test]
fn says_why_there_are_no_messages() {
    let blank = ThreadState::default();
    assert_eq!(instead(&blank, 0, None), Some(Instead::Loading));
    let offline = unreachable(None);
    assert_eq!(
        instead(&blank, 0, offline.as_deref()),
        Some(Instead::Failed("The environment is not connected.".into()))
    );
    assert_eq!(unreachable(Some(ConnectionStatus::Connected)), None);
    let deleted = ThreadState {
        status: ThreadStatus::Deleted,
        ..ThreadState::default()
    };
    assert!(matches!(
        instead(&deleted, 0, None),
        Some(Instead::Failed(_))
    ));
    assert_eq!(instead(&messages(0..0), 0, None), Some(Instead::Empty));
    // Messages from before the connection was lost stay.
    let mut cached = messages(0..2);
    cached.status = ThreadStatus::Cached;
    assert_eq!(instead(&cached, 2, offline.as_deref()), None);
    assert_eq!(syncing(&cached).as_deref(), Some("Syncing messages..."));
    cached.error = Some("Timed out".into());
    let failed = syncing(&cached);
    assert_eq!(
        failed.as_deref(),
        Some("Could not sync messages: Timed out")
    );
}

fn open(state: ThreadState, cx: &mut TestAppContext) -> (Entity<TimelineView>, AnyWindowHandle) {
    open_sized(state, size(px(900.), px(700.)), cx)
}

fn open_sized(
    state: ThreadState,
    room: gpui_kit::Size<gpui_kit::Pixels>,
    cx: &mut TestAppContext,
) -> (Entity<TimelineView>, AnyWindowHandle) {
    let view = cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::dark(), cx);
        cx.new(|cx| TimelineView::recorded(state, NOW, cx))
    });
    let timeline = view.clone();
    let window = open_window(room, move |_, _| timeline.into(), cx);
    (view, window)
}

fn open_window(
    room: gpui_kit::Size<gpui_kit::Pixels>,
    content: impl FnOnce(&mut Window, &mut App) -> AnyView + 'static,
    cx: &mut TestAppContext,
) -> AnyWindowHandle {
    let opening = cx.update(|cx| {
        let bounds = Bounds::new(point(px(0.), px(0.)), room);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..WindowOptions::default()
        };
        cx.open_window(options, |window, cx| {
            let content = content(window, cx);
            cx.new(|cx| component::Root::new(content, window, cx))
        })
    });
    cx.run_until_parked();
    let mut opening = std::pin::pin!(opening);
    let mut waker = std::task::Context::from_waker(std::task::Waker::noop());
    let std::task::Poll::Ready(window) = opening.as_mut().poll(&mut waker) else {
        panic!("the window has not opened");
    };
    window.expect("window opens").into()
}

fn draw(window: AnyWindowHandle, cx: &mut TestAppContext) {
    cx.update_window(window, |_, window, cx| {
        window.refresh();
        let _ = window.draw(cx);
    })
    .expect("window draws");
    cx.run_until_parked();
}

fn show(view: &Entity<TimelineView>, state: ThreadState, cx: &mut TestAppContext) {
    view.update(cx, |view, cx| view.show(Arc::new(state), None, cx));
}

#[gpui_kit::test]
fn a_timeline_without_room_draws(cx: &mut TestAppContext) {
    let (_, window) = open_sized(messages(0..50), size(px(900.), px(0.)), cx);
    draw(window, cx);
}

#[gpui_kit::test]
fn five_thousand_messages_open_at_the_end_and_draw_few(cx: &mut TestAppContext) {
    let (view, window) = open(messages(0..5_000), cx);
    draw(window, cx);
    view.read_with(cx, |view, _| {
        assert!(view.list.is_following_tail());
        let visible = view.visible_rows();
        assert_eq!(visible.end, view.rows.items.len());
        assert!(visible.len() < 60, "{visible:?}");
        assert!(view.texts.len() < 200);
    });
    // The last message grows, and a new one follows.
    show(&view, messages(0..5_001), cx);
    draw(window, cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.visible_rows().end, view.rows.items.len());
    });
}

#[gpui_kit::test]
fn older_turns_load_above_what_the_reader_sees(cx: &mut TestAppContext) {
    let (view, window) = open(messages(1_000..1_100), cx);
    view.update(cx, |view, cx| view.scroll_to_row(10, cx));
    draw(window, cx);
    let first = |view: &TimelineView| {
        let at = view.list.logical_scroll_top();
        (
            view.rows.items[at.item_ix - LEAD].key.clone(),
            at.offset_in_item,
        )
    };
    let before = view.read_with(cx, |view, _| first(view));
    show(&view, messages(800..1_100), cx);
    draw(window, cx);
    assert_eq!(view.read_with(cx, |view, _| first(view)), before);
    // What arrives at the end does not move the reader either.
    show(&view, messages(800..1_150), cx);
    draw(window, cx);
    view.read_with(cx, |view, _| {
        assert_eq!(first(view), before);
        assert!(view.is_away_from_end());
    });
    view.update(cx, |view, cx| view.scroll_to_end(cx));
    draw(window, cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.visible_rows().end, view.rows.items.len());
        assert!(!view.is_away_from_end());
    });
}

#[gpui_kit::test]
fn a_user_message_shows_single_tildes_and_indentation_as_typed(cx: &mut TestAppContext) {
    let text = "Install ~/a/x, then read (~/a/guide.md).\n    Indented line";
    let (view, window) = open(
        thread(vec![json!({
            "id": "u1", "type": "user_message", "status": "completed", "text": text,
        })]),
        cx,
    );
    draw(window, cx);
    let rendered = view.update(cx, |view, cx| {
        let row = view
            .rows
            .items
            .iter()
            .find(|row| *row.key.item == *"u1")
            .expect("the user message")
            .clone();
        let source = super::texts::user_message_markdown(row.text());
        let state = view.texts.state(&row.key, &source, cx);
        let rendered = state.read(cx).rendered_text();
        rendered.as_str().replace('\u{a0}', " ")
    });
    assert!(
        rendered.contains("Install ~/a/x, then read (~/a/guide.md)."),
        "{rendered}"
    );
    assert!(rendered.contains("    Indented line"), "{rendered}");
}

#[gpui_kit::test]
fn a_rebuilt_member_session_keeps_the_visible_row(cx: &mut TestAppContext) {
    let (view, window) = open(messages(1_000..1_100), cx);
    view.update(cx, |view, cx| {
        view.is_watched = true;
        view.scroll_to_row(10, cx);
    });
    draw(window, cx);

    let refreshed = (900..1_010)
        .chain(1_011..1_020)
        .chain(std::iter::once(1_010))
        .chain(1_020..1_100)
        .map(message)
        .collect();
    show(&view, thread(refreshed), cx);
    draw(window, cx);
    view.read_with(cx, |view, _| {
        let top = view.list.logical_scroll_top();
        assert!(view.rows.items[top.item_ix - LEAD].is_entry("i1010"));
    });
}

#[gpui_kit::test]
fn a_watched_timeline_hands_subagent_links_to_its_host(cx: &mut TestAppContext) {
    let (view, window) = open(messages(0..2), cx);
    let opened = Rc::new(RefCell::new(Vec::new()));
    let received = opened.clone();
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |view, cx| {
            view.is_watched = true;
            view.on_subagent = Some(Rc::new(move |id, _, _| {
                received.borrow_mut().push(id.to_owned());
            }));
            view.open_subagent("kilo-child", window, cx);
        });
    })
    .expect("watched timeline is open");
    assert_eq!(opened.borrow().as_slice(), ["kilo-child"]);
}

#[gpui_kit::test]
fn everything_opens_in_light_and_dark(cx: &mut TestAppContext) {
    let (view, window) = open(conversation(), cx);
    let closed = view.read_with(cx, |view, _| view.rows.items.len());
    view.update(cx, open_everything);
    for theme in [Theme::light(), Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        view.update(cx, |view, cx| view.scroll_to_row(0, cx));
        draw(window, cx);
        view.update(cx, |view, cx| view.scroll_to_end(cx));
        draw(window, cx);
    }
    let opened = view.read_with(cx, |view, _| view.rows.items.len());
    assert!(opened > closed);
}

#[gpui_kit::test]
fn a_match_brings_its_message_into_view(cx: &mut TestAppContext) {
    let (view, window) = open(messages(0..300), cx);
    draw(window, cx);
    let found = crate::screens::thread::find::FindMatch {
        entry: "i12".into(),
        query: "WRAP".into(),
        occurrence: 1,
    };
    view.update(cx, |view, cx| view.show_match(Some(found), cx));
    for _ in 0..3 {
        draw(window, cx);
    }
    view.read_with(cx, |view, _| {
        let at = view.rows.items.iter().position(|row| row.is_entry("i12"));
        let at = at.expect("the message");
        assert!(view.visible_rows().contains(&at));
        assert_eq!(view.texts.marked(&view.rows.items[at].key), view.mark);
    });
}

#[test]
fn a_reader_needs_all_rows_or_those_from_one_item_on() {
    assert_eq!(Reader::default().reach(), None);
    let open = Reader {
        open_from: Some("i1".into()),
        ..Reader::default()
    };
    assert_eq!(open.clone().reach(), Some(HistoryReach::From("i1".into())));
    let uses: [fn(&mut Reader); 7] = [
        |reader| reader.away = true,
        |reader| reader.at_start = true,
        |reader| reader.loading = true,
        |reader| reader.revealing = true,
        |reader| reader.finding = true,
        |reader| reader.rewinding = true,
        |reader| reader.at_minimap = true,
    ];
    for used in uses {
        let mut reader = open.clone();
        used(&mut reader);
        assert_eq!(
            reader.clone().reach(),
            Some(HistoryReach::All),
            "{reader:?}"
        );
    }
}

fn reader(view: &Entity<TimelineView>, cx: &mut TestAppContext) -> Reader {
    view.read_with(cx, |view, cx| view.reader(cx))
}

#[gpui_kit::test]
fn the_view_sees_what_the_reader_does(cx: &mut TestAppContext) {
    let (view, window) = open(messages(0..300), cx);
    draw(window, cx);
    assert_eq!(reader(&view, cx), Reader::default());

    view.update(cx, |view, cx| view.scroll_to_row(100, cx));
    draw(window, cx);
    assert!(reader(&view, cx).away);
    view.update(cx, |view, cx| view.scroll_to_end(cx));
    draw(window, cx);
    assert_eq!(reader(&view, cx), Reader::default());

    let selected = view.update(cx, |view, cx| {
        let row = view.rows.items.last().unwrap().clone();
        view.texts.state(&row.key, row.text(), cx)
    });
    selected.update(cx, |state, cx| state.select_all(cx));
    cx.run_until_parked();
    let last = view.read_with(cx, |view, _| {
        view.rows.items.last().unwrap().item.id().to_owned()
    });
    assert_eq!(reader(&view, cx).open_from.as_deref(), Some(last.as_str()));
    selected.update(cx, |state, cx| state.clear_selection(cx));
    assert_eq!(reader(&view, cx).open_from, None);

    let found = crate::screens::thread::find::FindMatch {
        entry: "i299".into(),
        query: "wrap".into(),
        occurrence: 0,
    };
    view.update(cx, |view, cx| view.show_match(Some(found), cx));
    assert!(reader(&view, cx).finding);
    view.update(cx, |view, cx| view.show_match(None, cx));
    assert!(!reader(&view, cx).finding);
}

#[gpui_kit::test]
fn a_fold_the_reader_opened_counts_until_it_is_closed_or_gone(cx: &mut TestAppContext) {
    let (view, _) = open(conversation(), cx);
    let fold = view.read_with(cx, |view, _| {
        view.rows.items.iter().find_map(|row| match &row.kind {
            RowKind::Fold { fold, .. } => Some(fold.key.to_string()),
            _ => None,
        })
    });
    let fold = fold.expect("a fold");
    view.update(cx, |view, cx| view.toggle(&fold, cx));
    assert!(reader(&view, cx).open_from.is_some());
    view.update(cx, |view, cx| view.toggle(&fold, cx));
    assert_eq!(reader(&view, cx).open_from, None);

    view.update(cx, |view, cx| view.toggle(&fold, cx));
    show(&view, messages(0..3), cx);
    assert_eq!(reader(&view, cx).open_from, None);
}

#[gpui_kit::test]
fn rows_that_leave_at_the_end_do_not_move_the_reader(cx: &mut TestAppContext) {
    let (view, window) = open(messages(0..150), cx);
    view.update(cx, |view, cx| view.scroll_to_row(0, cx));
    draw(window, cx);
    view.update(cx, |view, cx| view.scroll_to_end(cx));
    draw(window, cx);
    let gone = view.read_with(cx, |view, _| view.rows.items[0].key.clone());
    assert!(view.read_with(cx, |view, _| view.texts.holds(&gone)));
    view.update(cx, |view, _| {
        view.open_messages.insert(Arc::clone(&gone.item));
    });

    show(&view, messages(100..150), cx);
    draw(window, cx);
    view.read_with(cx, |view, _| {
        assert!(view.list.is_following_tail());
        assert_eq!(view.visible_rows().end, view.rows.items.len());
        assert!(!view.texts.holds(&gone));
        assert!(view.open_messages.is_empty());
    });
}

#[gpui_kit::test]
fn a_turn_that_streams_at_the_end_drops_front_rows_without_a_step(cx: &mut TestAppContext) {
    let (view, window) = open(messages(0..150), cx);
    draw(window, cx);
    let end = |view: &TimelineView| {
        let last = view.list.bounds_for_item(view.rows.items.len() - 1 + LEAD);
        (view.list.viewport_bounds().bottom() - last.expect("the last row").bottom()).abs()
    };
    let before = view.read_with(cx, |view, _| end(view));
    for from in 1..4 {
        show(&view, messages(from * 20..150 + from), cx);
        // Also before the list is laid out again, which the button reads.
        view.read_with(cx, |view, _| assert!(!view.is_away_from_end()));
        draw(window, cx);
        view.read_with(cx, |view, _| {
            assert!(view.list.is_following_tail());
            assert!(!view.is_away_from_end());
            assert_eq!(end(view), before);
        });
    }
}

#[gpui_kit::test]
fn the_keys_work_after_the_focused_row_left_the_screen(cx: &mut TestAppContext) {
    let (view, window) = open(messages(0..300), cx);
    draw(window, cx);
    let (text, words) = view.update(cx, |view, cx| {
        let row = view.rows.items.last().unwrap().clone();
        (view.texts.state(&row.key, row.text(), cx), row)
    });
    // A drag over its first words focuses the row's text and selects them.
    let bounds = text.read_with(cx, |text, _| text.bounds());
    let from = bounds.origin + point(px(1.), px(8.));
    let to = from + point(px(200.), px(0.));
    let mut at = VisualTestContext::from_window(window, cx);
    at.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    at.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    at.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    draw(window, cx);
    let copy = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    };
    let copied = |cx: &mut TestAppContext| {
        cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
        cx.simulate_keystrokes(window, copy);
        cx.read_from_clipboard().and_then(|item| item.text())
    };
    let selected = copied(cx);
    let start = &words.text()[..4];
    assert!(
        selected
            .as_deref()
            .is_some_and(|text| text.starts_with(start))
    );

    cx.simulate_keystrokes(window, "home");
    draw(window, cx);
    draw(window, cx);
    view.read_with(cx, |view, _| assert!(!view.list.is_following_tail()));

    cx.simulate_keystrokes(window, "end");
    draw(window, cx);
    view.read_with(cx, |view, _| assert!(view.list.is_following_tail()));
}

/// A plain click into the last row's text, which focuses it and selects nothing.
fn click_last_row(view: &Entity<TimelineView>, window: AnyWindowHandle, cx: &mut TestAppContext) {
    let bounds = view.update(cx, |view, cx| {
        let row = view.rows.items.last().unwrap().clone();
        view.texts.state(&row.key, row.text(), cx).read(cx).bounds()
    });
    let at = bounds.origin + point(px(5.), px(8.));
    VisualTestContext::from_window(window, cx).simulate_click(at, Modifiers::default());
    draw(window, cx);
}

/// Lets go of the text that a click focused, so that nothing owns its focus handle.
fn drop_the_row_texts(
    view: &Entity<TimelineView>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    view.update(cx, |view, cx| {
        view.list.scroll_to(ListOffset {
            item_ix: view.rows.items.len() / 2,
            offset_in_item: px(0.),
        });
        view.texts.retain(&HashSet::new());
        cx.notify();
    });
    cx.run_until_parked();
    draw(window, cx);
}

fn press(window: AnyWindowHandle, key: &str, cx: &mut TestAppContext) {
    cx.simulate_keystrokes(window, key);
    for _ in 0..3 {
        draw(window, cx);
    }
}

fn top(view: &Entity<TimelineView>, cx: &mut TestAppContext) -> (usize, gpui_kit::Pixels) {
    view.read_with(cx, |view, _| {
        let at = view.list.logical_scroll_top();
        (at.item_ix, at.offset_in_item)
    })
}

#[gpui_kit::test]
fn the_keys_load_page_after_page_after_a_click(cx: &mut TestAppContext) {
    let paged = |from: usize| {
        let mut state = messages(from..600);
        state.history.has_more = from > 0;
        state
    };
    let (view, window) = open(paged(300), cx);
    draw(window, cx);
    click_last_row(&view, window, cx);
    drop_the_row_texts(&view, window, cx);

    for (older, oldest) in [(150, "i300"), (0, "i150")] {
        press(window, "home", cx);
        view.read_with(cx, |view, _| {
            assert_eq!(view.list.logical_scroll_top().item_ix, 0);
            assert!(view.rows.items[0].is_entry(oldest));
        });
        // The page that this asked for arrives.
        show(&view, paged(older), cx);
        draw(window, cx);
    }
    press(window, "home", cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.list.logical_scroll_top().item_ix, 0);
        assert!(view.rows.items[0].is_entry("i0"));
    });

    press(window, "end", cx);
    for _ in 0..4 {
        let before = top(&view, cx);
        press(window, "pageup", cx);
        assert!(top(&view, cx) < before);
    }
    press(window, "end", cx);
    view.read_with(cx, |view, _| assert!(view.list.is_following_tail()));
}

/// The timeline with a message box below it.
struct Beside {
    timeline: Entity<TimelineView>,
    message: Entity<InputState>,
}

impl Render for Beside {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().h(px(600.)).child(self.timeline.clone()))
            .child(Input::new(&self.message))
    }
}

#[gpui_kit::test]
fn the_message_box_keeps_the_keyboard_when_rows_leave(cx: &mut TestAppContext) {
    let (view, _) = open(messages(0..300), cx);
    let message = Rc::new(RefCell::new(None));
    let window = open_window(
        size(px(900.), px(700.)),
        {
            let (timeline, message) = (view.clone(), message.clone());
            move |window, cx| {
                let input = cx.new(|cx| InputState::new(window, cx));
                *message.borrow_mut() = Some(input.clone());
                cx.new(|_| Beside {
                    timeline,
                    message: input,
                })
                .into()
            }
        },
        cx,
    );
    let message = message.borrow_mut().take().unwrap();
    draw(window, cx);
    click_last_row(&view, window, cx);
    cx.update_window(window, |_, window, cx| {
        message.update(cx, |message, cx| message.focus(window, cx));
    })
    .unwrap();
    draw(window, cx);
    drop_the_row_texts(&view, window, cx);
    cx.simulate_input(window, "hello");
    message.read_with(cx, |message, _| assert_eq!(message.value(), "hello"));
}

fn command(name: &str) -> Value {
    json!({"id": name, "type": "command_execution", "runId": "r1", "status": "completed",
        "input": format!("echo {name}"), "output": "one\ntwo\nthree\nfour\nfive\nsix\nseven"})
}

/// A turn that runs, with these items.
fn running(items: Vec<Value>) -> ThreadState {
    state(&json!({"thread": {"id": "thread-1"}, "items": items,
        "runs": [{"id": "r1", "status": "running", "ordinal": 1}]}))
}

fn is_open(rows: &[TimelineRow], name: &str) -> bool {
    rows.iter().any(|row| {
        *row.key.item == *name && matches!(&row.kind, RowKind::Step(step) if step.body.is_some())
    })
}

/// Where the row of an item is on the window.
fn place(view: &Entity<TimelineView>, name: &str, cx: &mut TestAppContext) -> Bounds<Pixels> {
    view.read_with(cx, |view, _| {
        let is_it =
            |row: &TimelineRow| *row.key.item == *name && matches!(row.kind, RowKind::Step(_));
        let at = view.rows.items.iter().position(is_it).expect("a step");
        view.list.bounds_for_item(at + LEAD).expect("it is drawn")
    })
}

fn mouse(window: AnyWindowHandle, at: Point<Pixels>, down: bool, cx: &mut TestAppContext) {
    let mut window_cx = VisualTestContext::from_window(window, cx);
    if down {
        window_cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    } else {
        window_cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    }
    draw(window, cx);
}

#[gpui_kit::test]
fn a_click_opens_a_step_and_brings_what_it_shows_into_view(cx: &mut TestAppContext) {
    let mut items: Vec<Value> = (0..30).map(message).collect();
    items.push(command("c1"));
    // The step that is the last one is part of the line for what runs now.
    items.push(message(31));
    let (view, window) = open(running(items), cx);
    draw(window, cx);
    let at = place(&view, "c1", cx).center();
    mouse(window, at, true, cx);
    mouse(window, at, false, cx);
    draw(window, cx);
    view.read_with(cx, |view, _| assert!(is_open(&view.rows.items, "c1")));
    let bottom = view.read_with(cx, |view, _| view.list.viewport_bounds().bottom());
    let opened = place(&view, "c1", cx);
    assert!(opened.bottom() <= bottom + px(1.), "{opened:?} {bottom:?}");

    let at = opened.origin + point(opened.size.width / 2., px(14.));
    mouse(window, at, true, cx);
    mouse(window, at, false, cx);
    view.read_with(cx, |view, _| assert!(!is_open(&view.rows.items, "c1")));
}

#[gpui_kit::test]
fn a_thread_that_is_only_watched_cannot_be_forked(cx: &mut TestAppContext) {
    let mut answer = message(1);
    answer["runId"] = json!("r1");
    let (view, window) = open(thread(vec![message(0), answer]), cx);
    draw(window, cx);
    let can_fork = |view: &TimelineView, cx: &App| {
        let mut rows = view.rows.items.iter();
        rows.any(|row| view.can_fork(row, cx))
    };
    view.read_with(cx, |view, cx| assert!(can_fork(view, cx)));
    view.update(cx, |view, cx| {
        view.is_watched = true;
        cx.notify();
    });
    draw(window, cx);
    view.read_with(cx, |view, cx| assert!(!can_fork(view, cx)));
}

#[gpui_kit::test]
fn a_thought_of_one_line_opens(cx: &mut TestAppContext) {
    let thought = json!({"id": "t1", "type": "reasoning", "runId": "r1", "status": "completed",
        "text": "No task handed, just answer."});
    let items = vec![message(0), thought, command("c1"), message(1)];
    let (view, window) = open(running(items), cx);
    view.update(cx, open_everything);
    draw(window, cx);
    view.read_with(cx, |view, _| {
        let step = view.rows.items.iter().find_map(|row| match &row.kind {
            RowKind::Step(step) if *row.key.item == *"t1" => Some(step),
            _ => None,
        });
        let step = step.expect("the thought");
        assert!(step.expands && step.body.is_some());
        assert_eq!(step.label, "Thought");
    });
}

#[gpui_kit::test]
fn a_step_that_moves_during_the_click_opens_and_stays_open(cx: &mut TestAppContext) {
    let mut items: Vec<Value> = (0..30).map(message).collect();
    items.push(command("c1"));
    items.push(message(31));
    let (view, window) = open(running(items.clone()), cx);
    draw(window, cx);
    let before = place(&view, "c1", cx);
    mouse(window, before.center(), true, cx);
    items.push(message(37));
    show(&view, running(items.clone()), cx);
    draw(window, cx);
    assert!(place(&view, "c1", cx).bottom() < before.top());
    mouse(window, before.center(), false, cx);
    view.read_with(cx, |view, _| {
        assert!(is_open(&view.rows.items, "c1"));
        assert!(!view.list.is_following_tail());
    });

    let read = place(&view, "c1", cx).top();
    items.push(message(38));
    show(&view, running(items), cx);
    draw(window, cx);
    assert_eq!(place(&view, "c1", cx).top(), read);
}

#[test]
fn an_opened_step_does_not_go_into_the_earlier_ones() {
    let mut rows = Rows::default();
    let commands = |count: usize| {
        let names = (0..count).map(|at| command(&format!("c{at}")));
        running(names.collect())
    };
    sync(&mut rows, &commands(4));
    let group = rows.items.iter().find_map(|row| match &row.kind {
        RowKind::Group(group) => Some(group.key.clone()),
        _ => None,
    });
    rows.toggle(&group.expect("a group"));
    sync(&mut rows, &commands(4));
    let step = rows.items.iter().find_map(|row| match &row.kind {
        RowKind::Step(step) if *row.key.item == *"c1" => Some(step.key.clone()),
        _ => None,
    });
    rows.toggle(&step.expect("a step"));
    sync(&mut rows, &commands(4));
    assert!(is_open(&rows.items, "c1"));
    sync(&mut rows, &commands(12));
    assert!(is_open(&rows.items, "c1"));
}

#[gpui_kit::test]
fn rows_take_the_width_of_their_column_at_once(cx: &mut TestAppContext) {
    let view = cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::dark(), cx);
        cx.new(|cx| TimelineView::recorded(messages(0..20), NOW, cx))
    });
    let shown = view.clone();
    open_window(
        size(px(900.), px(700.)),
        move |_, cx| cx.new(|_| Column(shown)).into(),
        cx,
    );
    assert_eq!(view.read_with(cx, |view, _| view.width), px(500.));
}

/// A timeline in a narrow part of its window.
struct Column(Entity<TimelineView>);

impl Render for Column {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w(px(500.)).h_full().child(self.0.clone())
    }
}

#[gpui_kit::test]
fn the_light_moves_only_while_the_agent_works(cx: &mut TestAppContext) {
    let items = vec![message(1), command("c1")];
    let (view, window) = open(running(items.clone()), cx);
    draw(window, cx);
    view.read_with(cx, |view, _| {
        assert!(view.light.is_none(), "a recorded thread")
    });

    view.update(cx, |view, _| view.now = None);
    draw(window, cx);
    view.read_with(cx, |view, _| assert!(view.light.is_some()));
    cx.executor().advance_clock(super::tools::light::STEP * 2);
    draw(window, cx);
    view.read_with(cx, |view, _| assert!(view.light.is_some()));

    show(&view, thread(items), cx);
    cx.executor().advance_clock(super::tools::light::STEP * 2);
    draw(window, cx);
    view.read_with(cx, |view, _| assert!(view.light.is_none()));
}
