//! Reads threads of a running server through the timeline and marks one as read. Run with
//! `ORTRES_TEST_SERVER=<http://host:port>` and `ORTRES_TEST_TOKEN_FILE=<path>`:
//! `cargo test -p ortres-desktop live_timeline -- --ignored --nocapture`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::load::{SizeHint, TextureLoader, TexturePoll};
use eframe::egui::{
    self, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, TextureOptions, vec2,
};
use ortres_client::store::{Row, ShellStatus, ThreadStatus};
use ortres_client::thread_visits::Visit;
use serde_json::json;

use super::Timeline;
use super::rows::{RowKind, TimelineRow};
use crate::i18n::I18n;
use crate::server::{Server, ServerTarget};
use crate::unported::Screen;
use crate::views::ViewContext;
use crate::views::settings::ClientSettings;
use crate::window_shell::{Theme, tokens};

struct Window {
    ctx: egui::Context,
    server: Server,
    timeline: Timeline,
    thread: String,
    focused: bool,
    minimized: bool,
    started: Instant,
    preferences: ClientSettings,
    /// The text on screen and where it is.
    shown: Vec<(String, Rect)>,
}

impl Window {
    fn frame(&mut self) -> Vec<String> {
        self.frame_with(Vec::new())
    }

    fn frame_with(&mut self, events: Vec<Event>) -> Vec<String> {
        let mut input = RawInput {
            events,
            time: Some(self.started.elapsed().as_secs_f64()),
            focused: self.focused,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0))),
            ..Default::default()
        };
        for viewport in input.viewports.values_mut() {
            viewport.minimized = Some(self.minimized);
            viewport.occluded = Some(false);
        }
        let screen = Screen::Thread {
            environment_id: String::new(),
            thread_id: self.thread.clone(),
        };
        let i18n = I18n::default();
        let mut output = self.ctx.run_ui(input, |ui| {
            let context = ViewContext {
                server: Some(&self.server),
                i18n: &i18n,
                tokens: &tokens(Theme::Dark),
                preferences: &self.preferences,
                screen: &screen,
            };
            self.timeline.show(ui, &context);
        });
        output.textures_delta.clear();
        let texts = output.shapes.iter().filter_map(|clipped| {
            let Shape::Text(text) = &clipped.shape else {
                return None;
            };
            let on_screen = text.visual_bounding_rect().intersects(clipped.clip_rect);
            on_screen.then(|| (text.galley.text().to_owned(), text.visual_bounding_rect()))
        });
        self.shown = texts.collect();
        self.shown.iter().map(|(text, _)| text.clone()).collect()
    }

    fn open(focused: bool) -> Self {
        let ctx = egui::Context::default();
        let target = ServerTarget {
            address: std::env::var("ORTRES_TEST_SERVER").expect("ORTRES_TEST_SERVER"),
            token_file: std::env::var("ORTRES_TEST_TOKEN_FILE")
                .expect("ORTRES_TEST_TOKEN_FILE")
                .into(),
        };
        let server = Server::open(&target, &ctx).unwrap();
        let mut window = Self {
            ctx,
            server,
            timeline: Timeline::default(),
            thread: "missing-thread".into(),
            focused,
            minimized: false,
            started: Instant::now(),
            preferences: ClientSettings::default(),
            shown: Vec::new(),
        };
        window.until("the shell is live", |window| {
            window.server.store.shell().status == ShellStatus::Live
        });
        window
    }

    fn click(&mut self, text: &str) {
        self.frame();
        let found = self.shown.iter().find(|(shown, _)| shown == text);
        let pos = found.unwrap_or_else(|| panic!("no {text:?}")).1.center();
        self.frame_with(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame_with(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.frame();
    }

    fn rows(&self) -> &[TimelineRow] {
        &self.timeline.shown.as_ref().unwrap().body.rows.items
    }

    fn dispatch(&self, command: serde_json::Value) {
        let session = self.server.connection.session().unwrap();
        let sent = session.rpc().call("orchestration.dispatchCommand", command);
        self.server.runtime().block_on(sent).unwrap();
    }

    /// The headers in the open thread: what each says and whether it is open.
    fn folds(&self) -> Vec<(String, bool)> {
        let folds = self.rows().iter().filter_map(|row| match &row.kind {
            RowKind::Fold { fold, label } => Some((label.clone(), fold.expanded)),
            _ => None,
        });
        folds.collect()
    }

    fn until(&mut self, what: &str, done: impl Fn(&mut Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out: {what}");
            self.frame();
            std::thread::sleep(Duration::from_millis(20));
        }
        println!("ok: {what}");
    }

    fn frames_for(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            self.frame();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn threads(&self) -> Arc<Vec<Row>> {
        let shell = self.server.store.shell();
        Arc::clone(&shell.snapshot.as_ref().unwrap().threads)
    }

    fn is_read(&self, id: &str) -> bool {
        let threads = self.threads();
        let thread = threads.iter().find(|row| row.id() == id).unwrap();
        // Both are UTC in one format, so they sort as text.
        thread.str("lastVisitedAt") >= thread.str("updatedAt")
    }

    fn is_live(&self) -> bool {
        let shown = self.timeline.shown.as_ref();
        shown.is_some_and(|shown| {
            shown.thread.thread_id() == self.thread
                && shown.thread.state().status == ThreadStatus::Live
        })
    }

    fn mark_unread(&self, id: &str) {
        let visit = Visit {
            visited_at: String::new(),
            opened: false,
        };
        // The command id comes from the same place as a visit's.
        let command_id = visit.command(id).unwrap()["commandId"].clone();
        let session = self.server.connection.session().unwrap();
        let command =
            json!({"type": "thread.mark-unread", "commandId": command_id, "threadId": id});
        self.server
            .runtime()
            .block_on(session.rpc().call("orchestration.dispatchCommand", command))
            .unwrap();
    }
}

#[test]
#[ignore = "needs a running server"]
fn live_timeline_shows_threads_and_marks_the_one_on_screen_read() {
    let mut window = Window::open(false);
    window.frames_for(Duration::from_millis(500));
    println!("a thread that does not exist: {:?}", window.frame());

    let threads = window.threads();
    println!("{} threads", threads.len());
    let mut finished = Vec::new();
    for thread in threads.iter().take(12) {
        window.thread = thread.id().to_owned();
        window.until("a thread is live", |window| window.is_live());
        window.frames_for(Duration::from_millis(100));
        let shown = window.frame();
        let laid_out = {
            let list = &mut window.timeline.shown.as_mut().unwrap().body.list;
            std::mem::take(&mut list.laid_out);
            window.frame();
            window.timeline.shown.as_ref().unwrap().body.list.laid_out
        };
        let rows = &window.timeline.shown.as_ref().unwrap().body.rows.items;
        let images = rows.iter().filter(|row| {
            let attachments = row.item.get("attachments").and_then(|list| list.as_array());
            attachments.is_some_and(|list| !list.is_empty())
        });
        println!(
            "{} rows, {laid_out} drawn, {} with attachments: {:?}",
            rows.len(),
            images.count(),
            shown.iter().take(6).collect::<Vec<_>>()
        );
        let is_image = |item: &serde_json::Value| item["type"] == "image";
        let has_image = rows.iter().any(|row| {
            let attachments = row.item.get("attachments").and_then(|list| list.as_array());
            attachments.is_some_and(|list| list.iter().any(is_image))
        });
        if has_image {
            window.until("an attached image is drawn", |window| {
                window.timeline.images.as_ref().unwrap().byte_size() > 0
            });
        }
        if thread.str("latestRunCompletedAt").is_some() {
            finished.push(thread.id().to_owned());
        }
    }
    let [read, other, ..] = &finished[..] else {
        panic!("needs two threads with a finished run");
    };

    window.thread.clone_from(other);
    window.until("another thread is live", |window| window.is_live());
    window.mark_unread(read);
    window.until("unread", |window| !window.is_read(read));
    window.focused = true;
    window.frames_for(Duration::from_secs(1));
    assert!(!window.is_read(read), "it is not on screen");
    println!("ok: still unread while another thread is on screen");

    window.focused = false;
    window.thread.clone_from(read);
    window.until("on screen without the focus", |window| window.is_live());
    window.frames_for(Duration::from_secs(1));
    assert!(!window.is_read(read), "the window has no focus");
    window.focused = true;
    window.minimized = true;
    window.frames_for(Duration::from_secs(1));
    assert!(!window.is_read(read), "the window is minimized");
    println!("ok: still unread while the window is not seen");

    window.minimized = false;
    window.until("read once seen", |window| window.is_read(read));

    window.mark_unread(read);
    window.until("unread again", |window| !window.is_read(read));
    window.frames_for(Duration::from_secs(1));
    assert!(
        !window.is_read(read),
        "a mark-unread stays on the open thread"
    );
    println!("ok: marking the open thread unread stays");
    window.thread.clone_from(other);
    window.frames_for(Duration::from_millis(200));
    window.thread.clone_from(read);
    window.until("read when opened again", |window| window.is_read(read));

    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/views/timeline/fixtures/red-16x8.jpg"
    );
    let uri = format!("ortres-markdown:{}", fixture.replace('\\', "/"));
    window.until("a JPEG comes from the server", |window| {
        let images = window.timeline.images.as_ref().unwrap();
        let options = TextureOptions::LINEAR;
        match images.load(&window.ctx, &uri, options, SizeHint::default()) {
            Ok(TexturePoll::Ready { texture }) => texture.size == vec2(16.0, 8.0),
            Ok(TexturePoll::Pending { .. }) => false,
            Err(error) => panic!("{error}"),
        }
    });
}

/// Reads the sample threads without the focus, so none is marked as read, and runs a turn in a
/// thread of its own, which it deletes.
#[test]
#[ignore = "needs a running server"]
fn live_turns_fold_and_the_settings_apply() {
    let mut window = Window::open(false);
    let threads = window.threads();
    let mut opened = false;
    // A run of this test that failed leaves its thread behind.
    let is_own = |thread: &&Row| thread.id().starts_with("native-timeline-");
    for thread in threads.iter().filter(is_own) {
        let id = thread.id();
        window.dispatch(
            json!({"type": "thread.delete", "commandId": format!("delete-{id}"),
            "threadId": id}),
        );
    }
    for thread in threads.iter().filter(|thread| !is_own(thread)) {
        window.thread = thread.id().to_owned();
        window.until("a thread is live", |window| window.is_live());
        window.frames_for(Duration::from_millis(100));
        let folds = window.folds();
        let rows = window.rows().len();
        let title = thread.str("title").unwrap_or_default();
        println!(
            "{title:?}: {rows} rows, folds {:?}",
            folds.iter().take(4).collect::<Vec<_>>()
        );
        let on_screen = folds.iter().find(|(label, _)| {
            window
                .shown
                .iter()
                .filter(|(shown, _)| shown == label)
                .count()
                == 1
        });
        if let Some((label, _)) = on_screen.cloned() {
            window.click(&label);
            assert!(
                window
                    .folds()
                    .iter()
                    .any(|(held, open)| *held == label && *open)
            );
            assert!(window.rows().len() > rows, "opening shows the work");
            window.click(&label);
            assert_eq!(window.rows().len(), rows);
            opened = true;
        }
        let tools = |window: &Window| {
            let is_tool = |row: &&TimelineRow| {
                matches!(row.kind, RowKind::Line(_))
                    && row.item.str("type") == Some("command_execution")
            };
            window.rows().iter().filter(is_tool).count()
        };
        let before = tools(&window);
        window
            .preferences
            .set("toolCallVisibility", json!("hideAll"))
            .unwrap();
        window.frame();
        assert_eq!(tools(&window), 0);
        window
            .preferences
            .set("toolCallVisibility", json!("showAll"))
            .unwrap();
        window.frame();
        assert_eq!(tools(&window), before);
    }
    println!("a sample turn was opened and closed: {opened}");

    let sample = threads
        .iter()
        .find(|row| row.str("title") == Some("Multi turn"))
        .unwrap();
    let id = format!("native-timeline-{}", jiff::Timestamp::now().as_nanosecond());
    window.dispatch(json!({
        "type": "thread.create", "commandId": format!("create-{id}"),
        "createdBy": "user", "creationSource": "web",
        "threadId": id, "projectId": sample.str("projectId"), "title": id,
        "modelSelection": sample.get("modelSelection"),
        "runtimeMode": sample.str("runtimeMode"),
        "interactionMode": sample.str("interactionMode"),
        "branch": null, "worktreePath": null,
    }));
    window.thread.clone_from(&id);
    window.until("the new thread is live", |window| window.is_live());
    window.dispatch(json!({
        "type": "message.dispatch", "commandId": format!("send-{id}"),
        "createdBy": "user", "creationSource": "web",
        "threadId": id, "messageId": format!("message-{id}"), "text": "How are you?",
        "attachments": [], "titleSeed": id, "modelSelection": sample.get("modelSelection"),
        "deliveryIntent": "auto", "dispatchMode": {"type": "start_immediately"},
    }));
    window.until("the answer is over", |window| {
        let is_timed =
            |row: &TimelineRow| matches!(row.kind, RowKind::Assistant { .. }) && row.time.is_some();
        window.rows().iter().any(is_timed)
    });
    println!(
        "own turn: {} rows, folds {:?}",
        window.rows().len(),
        window.folds()
    );
    let shown = window.frame();
    let ask = window
        .shown
        .iter()
        .find(|(text, _)| text.contains("How are you?"))
        .unwrap();
    let on_message = ask.1.center();
    window.frame_with(vec![Event::PointerMoved(on_message)]);
    let hovered = window.frame();
    let time: Vec<_> = hovered
        .iter()
        .filter(|text| !shown.contains(text))
        .collect();
    println!("on hover: {time:?}");
    assert_eq!(time.len(), 1);
    window.dispatch(
        json!({"type": "thread.delete", "commandId": format!("delete-{id}"),
        "threadId": id}),
    );
}
