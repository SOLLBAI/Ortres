//! Pins, unpins, renames and archives one thread of a running server through the window, then
//! puts it back. Run with `ORTRES_TEST_SERVER=<http://host:port>` and
//! `ORTRES_TEST_TOKEN_FILE=<path>`: `cargo test -p ortres-desktop live -- --ignored --nocapture`.

use std::time::{Duration, Instant};

use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, Vec2};
use ortres_client::store::{Row, ShellStatus};
use serde_json::json;

use super::commands::DISPATCH_METHOD;
use super::model;
use crate::app::App;
use crate::server::{Server, ServerTarget};

const PROOF_TITLE: &str = "Sidebar proof rename";

struct Window {
    ctx: egui::Context,
    app: App,
    /// A second connection that only watches what the server holds.
    observer: Server,
}

impl Window {
    fn frame(&mut self, events: Vec<Event>) -> Vec<(String, Rect)> {
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        };
        let mut output = self.ctx.run_ui(input, |ui| self.app.show(ui));
        output.textures_delta.clear();
        output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                Shape::Text(shape) => {
                    Some((shape.galley.text().to_owned(), shape.visual_bounding_rect()))
                }
                _ => None,
            })
            .collect()
    }

    fn until(&mut self, what: &str, done: impl Fn(&mut Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
        println!("ok: {what}");
    }

    fn position(&mut self, text: &str) -> Option<Pos2> {
        let shown = self.frame(Vec::new());
        let found = shown.into_iter().find(|(shown, _)| shown == text);
        found.map(|(_, rect)| rect.center())
    }

    fn click(&mut self, text: &str, button: PointerButton) {
        self.until(&format!("{text} on screen"), |window| {
            window.position(text).is_some()
        });
        let Some(pos) = self.position(text) else {
            return;
        };
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
    }

    fn menu(&mut self, row: &str, item: &str) {
        self.click(row, PointerButton::Secondary);
        self.click(item, PointerButton::Primary);
    }

    fn rename(&mut self, from: &str, to: &str) {
        self.menu(from, "Rename thread");
        self.frame(Vec::new());
        self.frame(vec![Event::Text(to.to_owned())]);
        for pressed in [true, false] {
            self.frame(vec![Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]);
        }
    }

    fn held(&self, id: &str) -> Option<Row> {
        let shell = self.observer.store.shell();
        let snapshot = shell.snapshot.as_ref()?;
        snapshot
            .threads
            .iter()
            .find(|thread| thread.id() == id)
            .cloned()
    }

    fn holds(&self, id: &str, key: &str, value: Option<&str>) -> bool {
        self.held(id).is_some_and(|thread| thread.str(key) == value)
    }
}

#[test]
#[ignore = "needs a running server"]
fn live_sidebar_changes_a_thread_and_puts_it_back() {
    let address = std::env::var("ORTRES_TEST_SERVER").expect("ORTRES_TEST_SERVER");
    let token_file = std::env::var("ORTRES_TEST_TOKEN_FILE").expect("ORTRES_TEST_TOKEN_FILE");
    let target = ServerTarget {
        address,
        token_file: token_file.into(),
    };
    let ctx = egui::Context::default();
    let mut app = App::new(&ctx);
    app.connect(target.clone(), &ctx);
    let observer = Server::open(&target, &egui::Context::default()).expect("observer");
    let mut window = Window { ctx, app, observer };
    window.until("the shell is live", |window| {
        window.observer.store.shell().status == ShellStatus::Live
    });
    window.until("the sidebar is drawn", |window| {
        window.position("Settings").is_some() && window.frame(Vec::new()).len() > 4
    });

    let shown = window.frame(Vec::new());
    let shell = window.observer.store.shell();
    let snapshot = shell.snapshot.as_ref().expect("snapshot");
    println!(
        "{} projects, {} threads",
        snapshot.projects.len(),
        snapshot.threads.len()
    );
    for (text, _) in &shown {
        println!("  | {text}");
    }
    let unique = |title: &str| {
        snapshot
            .threads
            .iter()
            .filter(|thread| thread.str("title") == Some(title))
            .count()
            == 1
    };
    let thread = snapshot
        .threads
        .iter()
        .find(|thread| {
            let title = thread.str("title").unwrap_or_default();
            model::is_listed(thread)
                && model::can_archive(thread)
                && thread.str("pinnedAt").is_none()
                && thread.str("snoozedUntil").is_none()
                && thread.str("settledOverride") != Some("settled")
                && thread.str("worktreePath").is_none()
                && unique(title)
                && shown.iter().any(|(text, _)| text == title)
        })
        .expect("a thread to change")
        .clone();
    let id = thread.id().to_owned();
    let title = thread.str("title").unwrap_or_default().to_owned();

    window.menu(&title, "Pin thread");
    window.until("pinned", |window| {
        window
            .held(&id)
            .is_some_and(|thread| thread.str("pinnedAt").is_some())
    });
    window.menu(&title, "Unpin thread");
    window.until("unpinned", |window| window.holds(&id, "pinnedAt", None));
    window.rename(&title, PROOF_TITLE);
    window.until("renamed", |window| {
        window.holds(&id, "title", Some(PROOF_TITLE))
    });
    window.rename(PROOF_TITLE, &title);
    window.until("title restored", |window| {
        window.holds(&id, "title", Some(&title))
    });
    window.menu(&title, "Archive thread");
    window.until("archived", |window| window.held(&id).is_none());

    // The sidebar has no archive list; put the thread back over the same method.
    let session = window.observer.connection.session().expect("session");
    let payload = json!({
        "type": "thread.unarchive",
        "commandId": uuid::Uuid::new_v4().to_string(),
        "threadId": id,
    });
    window
        .observer
        .runtime()
        .block_on(session.rpc().call(DISPATCH_METHOD, payload))
        .expect("unarchive");
    window.until("unarchived", |window| window.held(&id).is_some());
}
