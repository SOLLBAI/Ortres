//! Reads threads of a running server through the timeline and marks one as read. Run with
//! `ORTRES_TEST_SERVER=<http://host:port>` and `ORTRES_TEST_TOKEN_FILE=<path>`:
//! `cargo test -p ortres-desktop live_timeline -- --ignored --nocapture`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::load::{SizeHint, TextureLoader, TexturePoll};
use eframe::egui::{self, Pos2, RawInput, Rect, Shape, TextureOptions, vec2};
use ortres_client::store::{Row, ShellStatus, ThreadStatus};
use ortres_client::thread_visits::Visit;
use serde_json::json;

use super::Timeline;
use crate::i18n::I18n;
use crate::server::{Server, ServerTarget};
use crate::unported::Screen;
use crate::views::ViewContext;
use crate::window_shell::{Theme, tokens};

struct Window {
    ctx: egui::Context,
    server: Server,
    timeline: Timeline,
    thread: String,
    focused: bool,
    minimized: bool,
    started: Instant,
}

impl Window {
    fn frame(&mut self) -> Vec<String> {
        let mut input = RawInput {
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
                preferences: &crate::views::settings::ClientSettings::default(),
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
            on_screen.then(|| text.galley.text().to_owned())
        });
        texts.collect()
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
    let ctx = egui::Context::default();
    let target = ServerTarget {
        address: std::env::var("ORTRES_TEST_SERVER").expect("ORTRES_TEST_SERVER"),
        token_file: std::env::var("ORTRES_TEST_TOKEN_FILE")
            .expect("ORTRES_TEST_TOKEN_FILE")
            .into(),
    };
    let server = Server::open(&target, &ctx).unwrap();
    let mut window = Window {
        ctx,
        server,
        timeline: Timeline::default(),
        thread: "missing-thread".into(),
        focused: false,
        minimized: false,
        started: Instant::now(),
    };
    window.until("the shell is live", |window| {
        window.server.store.shell().status == ShellStatus::Live
    });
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
