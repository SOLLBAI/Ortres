//! Creates a thread on a running server, pins, renames, settles, snoozes, marks unread,
//! archives and deletes it through the window, so the server's other threads stay as they were.
//! Run with `ORTRES_TEST_SERVER=<http://host:port>` and
//! `ORTRES_TEST_TOKEN_FILE=<path>`: `cargo test -p ortres-desktop live -- --ignored --nocapture`.

use std::time::{Duration, Instant};

use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, Vec2};
use ortres_client::store::{Row, ShellStatus};
use serde_json::{Value, json};

use super::commands::DISPATCH_METHOD;
use super::{model, older};
use crate::app::App;
use crate::server::{Server, ServerTarget};

const PROOF_TITLE: &str = "Sidebar proof thread";
const RENAMED: &str = "Sidebar proof rename";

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

    /// A command the sidebar has no control for, over the same method.
    fn dispatch(&self, mut command: Value) {
        command["commandId"] = uuid::Uuid::new_v4().to_string().into();
        self.call(DISPATCH_METHOD, command);
    }

    fn call(&self, method: &str, payload: Value) -> Value {
        let session = self.observer.connection.session().expect("session");
        self.observer
            .runtime()
            .block_on(session.rpc().call(method, payload))
            .expect(method)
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

    // A run of this test that failed half way leaves its thread; remove it first.
    let leftover = |title: Option<&str>| matches!(title, Some(PROOF_TITLE | RENAMED));
    let shell = window.observer.store.shell();
    for thread in shell.snapshot.iter().flat_map(|held| held.threads.iter()) {
        if leftover(thread.str("title")) {
            window.dispatch(json!({ "type": "thread.delete", "threadId": thread.id() }));
        }
    }
    window.until("no leftovers", |window| {
        let shell = window.observer.store.shell();
        let mut threads = shell.snapshot.iter().flat_map(|held| held.threads.iter());
        !threads.any(|thread| leftover(thread.str("title")))
    });
    let shell = window.observer.store.shell();
    let snapshot = shell.snapshot.as_ref().expect("snapshot");
    let before: Vec<String> = snapshot.threads.iter().map(|t| t.id().to_owned()).collect();
    println!(
        "{} projects, {} threads, older settled: {}",
        snapshot.projects.len(),
        snapshot.threads.len(),
        snapshot.older_settled.is_some()
    );
    // The project and model of a listed thread on screen take the new one.
    let shown = window.frame(Vec::new());
    let like = snapshot
        .threads
        .iter()
        .find(|thread| {
            model::is_listed(thread)
                && thread
                    .str("title")
                    .is_some_and(|title| shown.iter().any(|(text, _)| text == title))
        })
        .expect("a thread on screen");
    // A replay model that answers and finishes; some of them stop to ask a question.
    let answers = snapshot
        .threads
        .iter()
        .filter(|thread| {
            thread.str("status") == Some("completed") || thread.str("status") == Some("idle")
        })
        .find(|thread| thread.str("latestRunCompletedAt").is_some())
        .and_then(|thread| thread.get("modelSelection"))
        .expect("a thread that finished a run");
    println!("model: {answers}");
    let id = uuid::Uuid::new_v4().to_string();
    window.dispatch(json!({
        "type": "thread.create", "createdBy": "user", "creationSource": "web",
        "threadId": id, "projectId": like.str("projectId"), "title": PROOF_TITLE,
        "modelSelection": answers, "runtimeMode": like.str("runtimeMode"),
        "interactionMode": like.str("interactionMode"), "branch": null, "worktreePath": null,
    }));
    window.until("created", |window| window.held(&id).is_some());

    let field = |window: &Window, key: &str| {
        window
            .held(&id)
            .and_then(|thread| thread.str(key).map(str::to_owned))
    };
    window.menu(PROOF_TITLE, "Pin thread");
    window.until("pinned", |w| field(w, "pinnedAt").is_some());
    window.menu(PROOF_TITLE, "Unpin thread");
    window.until("unpinned", |w| field(w, "pinnedAt").is_none());
    window.rename(PROOF_TITLE, RENAMED);
    window.until("renamed", |w| field(w, "title").as_deref() == Some(RENAMED));

    window.menu(RENAMED, "Settle thread");
    window.until("settled", |w| {
        field(w, "settledOverride").as_deref() == Some("settled")
    });
    // The older-threads read, with the cut moved past now so the new thread is below it.
    let before_future = json!({ "settledAt": "2100-01-01T00:00:00.000Z" });
    let page = window.call(
        older::METHOD,
        json!({ "before": before_future, "limit": 25 }),
    );
    let listed = page["threads"].as_array().expect("threads");
    assert!(listed.iter().any(|thread| thread["id"] == id.as_str()));
    let counts = window.call(
        older::METHOD,
        json!({ "before": before_future, "limit": 0 }),
    );
    assert!(!counts["counts"].as_array().expect("counts").is_empty());
    println!("ok: older settled page ({} rows) and counts", listed.len());
    window.menu(RENAMED, "Un-settle thread");
    window.until("un-settled", |w| {
        field(w, "settledOverride").as_deref() != Some("settled")
    });

    window.menu(RENAMED, "Snooze");
    window.click("In 1 hour", PointerButton::Primary);
    window.until("snoozed", |w| field(w, "snoozedUntil").is_some());
    window.click("Snoozed", PointerButton::Primary);
    window.menu(RENAMED, "Wake thread");
    window.until("woken", |w| field(w, "snoozedUntil").is_none());

    window.dispatch(json!({
        "type": "message.dispatch", "threadId": id, "messageId": uuid::Uuid::new_v4().to_string(),
        "text": "hello", "attachments": [], "dispatchMode": { "type": "queue_after_active" },
        "createdBy": "user", "creationSource": "web",
    }));
    window.until("a run finished", |window| {
        window
            .held(&id)
            .is_some_and(|thread| model::has_completed_run(&thread) && model::can_archive(&thread))
    });
    window.menu(RENAMED, "Mark unread");
    window.until("marked unread", |window| {
        window
            .held(&id)
            .is_some_and(|thread| model::has_unseen_completion(&thread))
    });

    window.menu(RENAMED, "Archive thread");
    window.until("archived", |window| window.held(&id).is_none());
    window.dispatch(json!({ "type": "thread.unarchive", "threadId": id }));
    window.until("unarchived", |window| window.held(&id).is_some());
    window.menu(RENAMED, "Delete");
    window.click("Confirm", PointerButton::Primary);
    window.until("deleted", |window| window.held(&id).is_none());

    let shell = window.observer.store.shell();
    let snapshot = shell.snapshot.as_ref().expect("snapshot");
    let after: Vec<String> = snapshot.threads.iter().map(|t| t.id().to_owned()).collect();
    assert_eq!(
        after.len(),
        before.len(),
        "the sample threads are as they were"
    );
    assert!(before.iter().all(|id| after.contains(id)));
}
