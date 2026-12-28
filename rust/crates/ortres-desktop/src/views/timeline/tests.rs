use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, OutputCommand, PointerButton,
    Pos2, RawInput, Rect, Shape, TouchPhase, Vec2, ViewportId, vec2,
};
use egui_commonmark::CommonMarkCache;
use jiff::tz::TimeZone;
use ortres_client::store::{
    HistoryMeta, Row, RowVisibility, Rows as Table, ThreadProjection, ThreadState, ThreadStatus,
    VisibleRow,
};
use ortres_client::timeline::ToolCallVisibility;
use serde_json::{Value, json};

use super::body::{Asked, Body, Surroundings};
use super::images::{Images, tests::arrive};
use crate::i18n::I18n;
use crate::views::changes::turns::tests::{checkpoint, rows as checkpoints};
use crate::views::clock::Clock;
use crate::window_shell::{Theme, tokens};

const WINDOW: Vec2 = vec2(900.0, 700.0);
/// 2026-01-02T12:00:00Z
const NOW: i64 = 1_767_355_200_000;

pub(super) struct Window {
    ctx: egui::Context,
    images: Arc<Images>,
    markdown: CommonMarkCache,
    pub(super) body: Body,
    size: Vec2,
    pub(super) visibility: ToolCallVisibility,
    pub(super) threads: Option<Arc<Vec<Row>>>,
    unreachable: Option<&'static str>,
    pub(super) asked: Asked,
    links: Vec<String>,
    repaint: Duration,
}

pub(super) fn window() -> Window {
    let ctx = egui::Context::default();
    let images = Images::install(&ctx);
    Window {
        ctx,
        images,
        markdown: CommonMarkCache::default(),
        body: Body::default(),
        size: WINDOW,
        visibility: ToolCallVisibility::ShowAll,
        threads: None,
        unreachable: None,
        asked: Asked::default(),
        links: Vec::new(),
        repaint: Duration::MAX,
    }
}

fn texts(shape: &Shape, clip: Rect, out: &mut Vec<(String, Rect)>) {
    match shape {
        Shape::Text(text) => {
            let rect = text.visual_bounding_rect();
            if rect.intersects(clip) {
                out.push((text.galley.text().to_owned(), rect));
            }
        }
        Shape::Vec(shapes) => shapes.iter().for_each(|shape| texts(shape, clip, out)),
        _ => {}
    }
}

impl Window {
    /// Draws a frame and returns the text on screen.
    pub(super) fn frame(&mut self, state: &ThreadState, events: Vec<Event>) -> Vec<(String, Rect)> {
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            ..Default::default()
        };
        self.body.list.laid_out = 0;
        let i18n = I18n::default();
        let mut asked = Asked::default();
        let mut output = self.ctx.run_ui(input, |ui| {
            let around = Surroundings {
                tokens: &tokens(Theme::Dark),
                i18n: &i18n,
                images: &self.images,
                markdown: &mut self.markdown,
                visibility: self.visibility,
                clock: &Clock::of("en-US", false, TimeZone::UTC),
                now_ms: NOW,
                workspace: Some("C:\\repo"),
                threads: self.threads.as_ref(),
                unreachable: self.unreachable,
            };
            let pass = self.body.show(ui, state, around);
            asked.earlier |= pass.earlier;
            asked.work.extend(pass.work);
            asked.file = asked.file.take().or(pass.file);
            asked.details.extend(pass.details);
            asked.thread = asked.thread.take().or(pass.thread);
            asked.changes = asked.changes.take().or(pass.changes);
        });
        self.asked = asked;
        self.repaint = output.viewport_output[&ViewportId::ROOT].repaint_delay;
        self.links = output
            .platform_output
            .commands
            .iter()
            .filter_map(|command| match command {
                OutputCommand::OpenUrl(link) => Some(link.url.clone()),
                _ => None,
            })
            .collect();
        output.textures_delta.clear();
        let mut shown = Vec::new();
        for clipped in &output.shapes {
            texts(&clipped.shape, clipped.clip_rect, &mut shown);
        }
        // egui paints this over widgets that share an id.
        assert!(!has(&shown, "First use of"), "{shown:?}");
        shown
    }

    pub(super) fn is_idle(&self) -> bool {
        self.repaint == Duration::MAX
    }

    pub(super) fn settle(&mut self, state: &ThreadState) -> Vec<(String, Rect)> {
        for _ in 0..4 {
            self.frame(state, Vec::new());
        }
        self.frame(state, Vec::new())
    }

    /// Turns the wheel; positive goes up.
    pub(super) fn wheel(&mut self, state: &ThreadState, points: f32) {
        let middle = (self.size / 2.0).to_pos2();
        // Fingers on a trackpad: egui spreads a wheel notch over several frames.
        let wheel = |phase, delta| Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(0.0, delta),
            phase,
            source: MouseWheelSource::Trackpad,
            modifiers: Modifiers::NONE,
        };
        let turn = [
            wheel(TouchPhase::Start, 0.0),
            wheel(TouchPhase::Move, points),
        ];
        let mut events = vec![Event::PointerMoved(middle)];
        events.extend(turn);
        self.frame(state, events);
    }

    /// Whether any frame of the click asked for something, in `asked`.
    pub(super) fn click(&mut self, state: &ThreadState, text: &str) {
        let shown = self.frame(state, Vec::new());
        self.click_at(state, place(&shown, text).center());
    }

    pub(super) fn click_at(&mut self, state: &ThreadState, at: Pos2) {
        self.frame(state, vec![Event::PointerMoved(at)]);
        let mut asked = Asked::default();
        let mut links = Vec::new();
        for pressed in [true, false] {
            let button = Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(state, vec![button]);
            asked.earlier |= self.asked.earlier;
            asked.work.append(&mut self.asked.work);
            asked.file = asked.file.take().or(self.asked.file.take());
            asked.details.append(&mut self.asked.details);
            asked.thread = asked.thread.take().or(self.asked.thread.take());
            asked.changes = asked.changes.take().or(self.asked.changes.take());
            links.append(&mut self.links);
        }
        self.asked = asked;
        self.links = links;
    }

    pub(super) fn press(&mut self, state: &ThreadState, key: Key) {
        for pressed in [true, false] {
            let event = Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            self.frame(state, vec![event]);
        }
    }
}

pub(super) fn place(shown: &[(String, Rect)], text: &str) -> Rect {
    let found = shown.iter().find(|(shown, _)| shown.contains(text));
    let on_screen: Vec<_> = shown.iter().map(|(text, _)| text).collect();
    found
        .unwrap_or_else(|| panic!("{text:?} is not in {on_screen:?}"))
        .1
}

pub(super) fn has(shown: &[(String, Rect)], text: &str) -> bool {
    shown.iter().any(|(shown, _)| shown.contains(text))
}

pub(super) fn visible(id: &str, item: Value) -> VisibleRow {
    VisibleRow {
        visibility: RowVisibility::Local,
        source_thread_id: "t".into(),
        source_item_id: id.into(),
        item: Row::from(item),
    }
}

/// Rows of every size: one-line messages, long prose, code, tables and tool lines. None of the
/// messages starts a turn, so nothing folds.
fn row(index: usize) -> VisibleRow {
    let item = match index % 5 {
        0 => json!({"type": "user_message", "inputIntent": "steer",
            "text": format!("m{index} please look at this")}),
        1 => json!({"type": "assistant_message", "text":
            format!("m{index} {}", "Long prose that wraps over lines. ".repeat(3 + index % 40))}),
        2 => json!({"type": "assistant_message", "text":
            format!("## m{index}\n\n```rust\nfn main() {{\n{}}}\n```\n", "    let x = 1;\n".repeat(index % 12))}),
        3 => json!({"type": "assistant_message", "text":
            format!("m{index}\n\n| a | b |\n|---|---|\n{}", "| **one** | `two` |\n".repeat(1 + index % 9))}),
        _ => json!({"type": "command_execution", "input": format!("ls m{index}")}),
    };
    visible(&format!("i{index}"), item)
}

pub(in crate::views) fn state_of(rows: Vec<VisibleRow>) -> ThreadState {
    let empty = Table::default;
    ThreadState {
        projection: Some(ThreadProjection {
            thread: Row::from(json!({"id": "t"})),
            runs: empty(),
            attempts: empty(),
            nodes: empty(),
            subagents: empty(),
            provider_sessions: empty(),
            provider_threads: empty(),
            provider_turns: empty(),
            runtime_requests: empty(),
            messages: empty(),
            plans: empty(),
            turn_items: empty(),
            checkpoint_scopes: empty(),
            checkpoints: empty(),
            context_handoffs: empty(),
            context_transfers: empty(),
            visible_turn_items: Arc::new(rows),
            updated_at: "".into(),
        }),
        status: ThreadStatus::Live,
        ..Default::default()
    }
}

fn rows(range: std::ops::Range<usize>) -> ThreadState {
    state_of(range.map(row).collect())
}

pub(super) fn message(text: &str) -> ThreadState {
    state_of(vec![visible(
        "a",
        json!({"type": "assistant_message", "text": text}),
    )])
}

fn with_history(mut state: ThreadState, change: impl FnOnce(&mut HistoryMeta)) -> ThreadState {
    change(&mut state.history);
    state
}

#[test]
fn five_thousand_rows_lay_out_only_what_is_on_screen() {
    let mut window = window();
    let state = rows(0..5_000);
    let opening = Instant::now();
    let shown = window.frame(&state, Vec::new());
    let opened = opening.elapsed();
    let first = window.body.list.laid_out;
    assert!(has(&shown, "ls m4999"));
    // Measured once out of view, then drawn; a window holds at most about 30 one-line rows.
    assert!(first <= 70, "{first} rows laid out to open");

    window.settle(&state);
    let mut most = 0;
    let mut longest = Duration::ZERO;
    let scrolling = Instant::now();
    for _ in 0..300 {
        let frame = Instant::now();
        window.wheel(&state, 300.0);
        longest = longest.max(frame.elapsed());
        most = most.max(window.body.list.laid_out);
    }
    let scrolled = scrolling.elapsed() / 300;
    assert!(most <= 70, "{most} rows laid out to scroll");
    let measured = window.body.rows.items.iter().filter(|row| row.measured);
    let measured = measured.count();
    assert!(measured < 3_000, "{measured} rows measured");

    window.settle(&state);
    let resting = Instant::now();
    for _ in 0..100 {
        window.frame(&state, Vec::new());
    }
    println!(
        "5,000 rows: open {opened:?} ({first} laid out), scroll {scrolled:?} a frame \
         (longest {longest:?}, most {most} laid out), still {:?} a frame",
        resting.elapsed() / 100
    );

    // Jumping to the start measures nothing in between.
    window.press(&state, Key::Home);
    assert!(has(&window.frame(&state, Vec::new()), "m0 please"));
    assert!(window.body.list.laid_out <= 70);
}

#[test]
fn scrolling_moves_what_is_on_screen_by_what_the_reader_turned() {
    let mut window = window();
    let state = rows(0..400);
    window.settle(&state);
    for _ in 0..40 {
        let before = window.settle(&state);
        window.wheel(&state, 60.0);
        let after = window.settle(&state);
        let kept = before.iter().find_map(|(text, rect)| {
            let named = text.starts_with('m') && text.as_bytes()[1].is_ascii_digit();
            let now = after.iter().find(|(shown, _)| named && shown == text)?;
            Some(now.1.top() - rect.top())
        });
        if let Some(moved) = kept {
            assert!((moved - 60.0).abs() <= 1.0, "moved {moved}");
        }
    }
}

#[test]
fn follows_new_text_only_from_the_end() {
    let mut window = window();
    let mut all: Vec<_> = (0..60).map(row).collect();
    window.settle(&state_of(all.clone()));
    let stream = |all: &mut Vec<VisibleRow>, words: usize| {
        let text = format!("{}tail{words}", "word ".repeat(words * 40));
        let item = json!({"type": "assistant_message", "text": text, "streaming": true});
        all.truncate(60);
        all.push(visible("streaming", item));
        state_of(all.clone())
    };
    for words in 1..6 {
        let shown = window.frame(&stream(&mut all, words), Vec::new());
        let end = place(&shown, &format!("tail{words}"));
        assert!(end.bottom() > WINDOW.y - 60.0 && end.bottom() <= WINDOW.y);
        assert!(!has(&shown, "Scroll to end"));
    }

    let state = stream(&mut all, 6);
    window.wheel(&state, 400.0);
    let before = window.settle(&state);
    assert!(has(&before, "Scroll to end"));
    let reading = before[0].clone();
    for words in 7..12 {
        let shown = window.frame(&stream(&mut all, words), Vec::new());
        assert!(shown.contains(&reading), "the text being read moved");
    }

    let state = stream(&mut all, 12);
    window.click(&state, "Scroll to end");
    let shown = window.settle(&state);
    assert!(has(&shown, "tail12") && !has(&shown, "Scroll to end"));
    window.wheel(&state, 400.0);
    window.settle(&state);
    window.wheel(&state, -500.0);
    window.settle(&state);
    assert!(
        window.body.list.follow,
        "scrolling back to the end follows again"
    );
}

#[test]
fn earlier_history_arrives_above_without_moving_the_text() {
    let mut window = window();
    let page = with_history(rows(500..600), |history| history.has_more = true);
    window.settle(&page);
    assert!(!window.asked.earlier);
    let mut asked = false;
    for _ in 0..400 {
        window.wheel(&page, 200.0);
        asked |= window.asked.earlier;
        if asked {
            break;
        }
    }
    assert!(asked, "scrolling up near the start asks for more");

    let loading = with_history(rows(500..600), |history| {
        history.has_more = true;
        history.loading = true;
    });
    let before = window.settle(&loading);
    assert!(!window.asked.earlier);
    let reading: Vec<_> = before
        .iter()
        .filter(|(text, _)| !text.contains("turns"))
        .collect();
    assert!(!reading.is_empty());
    let shown = window.frame(&rows(300..600), Vec::new());
    for text in reading {
        assert!(shown.contains(text), "{text:?} moved");
    }
}

#[test]
fn the_history_control_shows_each_state_and_loads_on_click() {
    let mut window = window();
    let page = with_history(rows(0..2), |history| history.has_more = true);
    window.settle(&page);
    window.click(&page, "Load earlier turns");
    assert!(window.asked.earlier);
    let loading = with_history(page.clone(), |history| history.loading = true);
    window.settle(&loading);
    window.click(&loading, "Loading earlier turns…");
    assert!(!window.asked.earlier);
    let failed = with_history(page, |history| history.error = Some("It broke".into()));
    let shown = window.settle(&failed);
    assert!(has(&shown, "It broke") && has(&shown, "Load earlier turns"));
}

#[test]
fn a_new_width_measures_again_and_keeps_the_place() {
    let mut window = window();
    let state = rows(0..300);
    window.settle(&state);
    for _ in 0..20 {
        window.wheel(&state, 200.0);
    }
    window.settle(&state);
    let anchor = window.body.place().anchor.unwrap();
    let measured = |window: &Window| {
        let rows = &window.body.rows.items;
        rows.iter().filter(|row| row.measured).count()
    };
    let before = measured(&window);
    window.size.x = 500.0;
    window.frame(&state, Vec::new());
    assert!(measured(&window) < before);
    assert!(window.body.list.laid_out <= 70);
    assert_eq!(window.body.place().anchor.unwrap().key, anchor.key);
}

#[test]
fn a_changed_row_is_measured_again_and_the_others_are_not() {
    let mut window = window();
    let mut all: Vec<_> = (0..10).map(row).collect();
    window.settle(&state_of(all.clone()));
    all[4] = visible("i4", json!({"type": "assistant_message", "text": "new"}));
    let next = state_of(all);
    let projection = next.projection.as_ref().unwrap();
    let rows = &mut window.body.rows;
    assert!(rows.sync(
        projection,
        ToolCallVisibility::ShowAll,
        Some("C:\\repo"),
        &I18n::default()
    ));
    let stale: Vec<_> = window
        .body
        .rows
        .items
        .iter()
        .filter(|row| !row.measured && &*row.key.item == "i4")
        .collect();
    assert_eq!(stale.len(), 1);
}

#[test]
fn reopens_where_the_reader_left() {
    let mut first = window();
    let state = rows(0..300);
    first.settle(&state);
    for _ in 0..20 {
        first.wheel(&state, 200.0);
    }
    let left = first.settle(&state);
    let mut second = window();
    second.body = Body::at(first.body.place());
    let shown = second.settle(&state);
    assert_eq!(left, shown);
}

#[test]
fn page_keys_scroll() {
    let mut window = window();
    let state = rows(0..100);
    window.settle(&state);
    let end = window.body.list.offset();
    window.press(&state, Key::PageUp);
    let up = window.body.list.offset();
    assert!(!window.body.list.follow && up < end);
    window.press(&state, Key::PageDown);
    window.press(&state, Key::End);
    assert!(window.body.list.follow);
}

#[test]
fn renders_markdown() {
    let mut window = window();
    let state = message(
        "# Title\n\nSome **bold** and `code`.\n\n- first\n- second\n\n| Name | Size |\n|---|---|\n| cell | 12 |\n\n```rust\nlet answer = 42;\n```\n\n[site](https://example.com/a)",
    );
    let shown = window.settle(&state);
    for text in [
        "Title", "bold", "code", "first", "second", "Name", "cell", "answer",
    ] {
        assert!(has(&shown, text), "{text}");
    }
    assert!(!has(&shown, "**") && !has(&shown, "```") && !has(&shown, "|---"));
    let title = place(&shown, "Title").height();
    assert!(title > place(&shown, "bold").height());
}

#[test]
fn opens_web_links_and_refuses_others() {
    let mut window = window();
    let web = message("[site](https://example.com/a)");
    window.settle(&web);
    window.click(&web, "site");
    assert_eq!(window.links, ["https://example.com/a"]);
    let file = message("[program](file:///C:/Windows/notepad.exe)");
    window.settle(&file);
    window.click(&file, "program");
    assert!(window.links.is_empty(), "a file never reaches the system");
    assert!(window.asked.file.is_some());
    let other = message("[program](ms-settings:about)");
    window.settle(&other);
    window.click(&other, "program");
    assert!(window.links.is_empty() && window.asked.file.is_none());
    let shown = window.frame(&other, Vec::new());
    assert!(has(&shown, "Unable to open link: ms-settings:about"));
}

#[test]
fn draws_attachments_once_they_arrive_and_names_those_that_fail() {
    let mut window = window();
    let state = state_of(vec![visible(
        "a",
        json!({"type": "user_message", "text": "see", "attachments": [
            {"type": "image", "id": "good", "name": "good.jpg"},
            {"type": "image", "id": "bad", "name": "bad.jpg"},
            {"type": "file", "id": "notes", "name": "notes.txt"},
        ]}),
    )]);
    let shown = window.settle(&state);
    assert!(has(&shown, "notes.txt") && !has(&shown, "Image unavailable"));
    let before = window.body.rows.items[0].height;
    let jpeg = include_bytes!("fixtures/red-16x8.jpg");
    arrive(&window.images, &window.ctx, "ortres-attachment:good", jpeg);
    arrive(&window.images, &window.ctx, "ortres-attachment:bad", b"?");
    let shown = window.settle(&state);
    assert!(has(&shown, "Image unavailable · bad.jpg"));
    assert!(!has(&shown, "good.jpg"));
    assert_ne!(window.body.rows.items[0].height, before);
}

#[test]
fn names_a_markdown_image_that_fails() {
    let mut window = window();
    let state = message("![shot](shots/a.png)");
    window.settle(&state);
    arrive(
        &window.images,
        &window.ctx,
        "ortres-markdown:shots/a.png",
        b"?",
    );
    assert!(has(
        &window.settle(&state),
        "Image unavailable · shots/a.png"
    ));
}

#[test]
fn a_finished_turn_says_what_it_changed_and_opens_it() {
    let item =
        |run: &str, text: &str| json!({"type": "assistant_message", "runId": run, "text": text});
    let mut state = state_of(vec![
        visible("1", item("a", "first part")),
        visible("2", item("a", "first end")),
        visible("3", item("b", "second end")),
    ]);
    let mut window = window();
    assert!(!has(&window.settle(&state), "Changed"));
    let projection = state.projection.as_mut().unwrap();
    projection.checkpoints = checkpoints(vec![checkpoint("a", 1)]);
    let shown = window.settle(&state);
    assert_eq!(
        shown
            .iter()
            .filter(|(text, _)| text.contains("Changed"))
            .count(),
        1
    );
    let line = place(&shown, "Changed 1 file");
    assert!(line.top() > place(&shown, "first end").top());
    assert!(line.top() < place(&shown, "second end").top());
    assert!(has(&shown, "+10") && has(&shown, "−2"));
    window.click(&state, "Changed 1 file");
    assert_eq!(window.asked.changes.as_deref(), Some("a"));
    // A turn without files says nothing.
    let mut nothing = checkpoint("a", 1);
    nothing["files"] = json!([]);
    state.projection.as_mut().unwrap().checkpoints = checkpoints(vec![nothing]);
    assert!(!has(&window.settle(&state), "Changed"));
}

#[test]
fn collapsed_work_loads_on_click() {
    let mut window = window();
    let state = state_of(vec![visible(
        "work",
        json!({"type": "command_execution", "input": "ls", "deferredWork": {"itemCount": 7}}),
    )]);
    window.settle(&state);
    window.click(&state, "Show 7 more");
    assert_eq!(window.asked.work, ["work".into()]);
    let loads = window.body.work_loads();
    super::body::lock(&loads).insert("work".into(), super::draw::WorkLoad::Failed);
    window.settle(&state);
    window.click(&state, "Couldn't load work. Click to retry.");
    assert_eq!(window.asked.work, ["work".into()]);
}

#[test]
fn user_messages_sit_at_the_right_edge() {
    let mut window = window();
    let shown = window.settle(&rows(0..2));
    let user = place(&shown, "m0 please");
    let answer = place(&shown, "m1 Long");
    let lane = (WINDOW.x + 768.0) / 2.0;
    assert!((lane - user.right() - 12.0).abs() < 3.0, "{user:?}");
    assert!(answer.left() < user.left());
}

#[test]
fn says_why_there_are_no_messages() {
    let mut window = window();
    let mut state = ThreadState::default();
    assert!(has(&window.settle(&state), "Loading messages..."));
    window.unreachable = Some("The server is off");
    assert!(has(&window.settle(&state), "The server is off"));
    window.unreachable = None;
    state.error = Some("It broke".into());
    assert!(has(&window.settle(&state), "It broke"));
    state.status = ThreadStatus::Deleted;
    let shown = window.settle(&state);
    assert!(has(&shown, "This thread is no longer available."));
    let shown = window.settle(&state_of(Vec::new()));
    assert!(has(&shown, "Send a message to start the conversation."));
}

#[test]
fn says_when_the_messages_may_be_old() {
    let mut window = window();
    let mut state = rows(0..3);
    state.status = ThreadStatus::Synchronizing;
    assert!(!has(
        &window.frame(&state, Vec::new()),
        "Syncing messages..."
    ));
    // Frames are a sixtieth of a second apart here.
    for _ in 0..40 {
        window.frame(&state, Vec::new());
    }
    assert!(has(&window.settle(&state), "Syncing messages..."));
    state.error = Some("It broke".into());
    let mut shown = Vec::new();
    for _ in 0..40 {
        shown = window.frame(&state, Vec::new());
    }
    assert!(has(&shown, "Could not sync messages: It broke"));
    window.unreachable = Some("The server is off");
    assert!(has(&window.settle(&state), "The server is off"));
}

#[test]
fn stops_repainting_when_nothing_changes() {
    let mut window = window();
    window.settle(&rows(0..200));
    let state = rows(0..200);
    window.settle(&state);
    for _ in 0..60 {
        window.frame(&state, Vec::new());
    }
    assert_eq!(window.repaint, Duration::MAX);
}

#[test]
fn a_long_message_is_drawn_in_parts() {
    let mut window = window();
    let paragraph = format!("{}\n\n", "word ".repeat(100));
    let state = message(&format!("{}the end", paragraph.repeat(400)));
    let shown = window.settle(&state);
    assert!(has(&shown, "the end"));
    assert!(window.body.rows.items.len() > 50);
    assert!(window.body.list.laid_out < 10);
}
