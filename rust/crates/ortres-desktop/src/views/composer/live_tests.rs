//! The composer against a running server, which `ORTRES_TEST_SERVER` and
//! `ORTRES_TEST_TOKEN_FILE` name. They send messages, so point them at a sample server.

use std::time::{Duration, Instant};

use eframe::egui::{
    CentralPanel, Color32, ColorImage, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect,
    Vec2,
};

use serde_json::json;

use super::*;
use crate::i18n::I18n;
use crate::server::{Server, ServerTarget};
use crate::window_shell::{Theme, tokens};

struct Live {
    ctx: Context,
    server: Server,
    composer: Composer,
    screen: Screen,
    key: DraftKey,
    thread: OpenThread,
    started: Instant,
}

fn key(key: Key, pressed: bool) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

const DISPATCH: &str = "orchestration.dispatchCommand";

impl Drop for Live {
    fn drop(&mut self) {
        let Some(session) = self.server.connection.session() else {
            return;
        };
        let delete = json!({"type": "thread.delete", "commandId": format!("delete-{}", self.key.1),
            "threadId": self.key.1});
        let deleted = session.rpc().call(DISPATCH, delete);
        if let Err(error) = self.server.runtime().block_on(deleted) {
            println!("the test thread stays: {error}");
        }
    }
}

struct Message {
    role: String,
    text: String,
    attachments: Value,
}

impl Live {
    /// Opens a new thread with the project and model of the sample thread with this title. It is
    /// deleted at the end.
    fn like(title: &str) -> Self {
        let variable = |name: &str| std::env::var(name).expect(name);
        let target = ServerTarget {
            address: variable("ORTRES_TEST_SERVER"),
            token_file: variable("ORTRES_TEST_TOKEN_FILE").into(),
        };
        let ctx = Context::default();
        let server = Server::open(&target, &ctx).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let (environment_id, sample, session) = loop {
            assert!(Instant::now() < deadline, "no thread {title:?}");
            std::thread::sleep(Duration::from_millis(20));
            let shell = server.store.shell();
            let row = shell.snapshot.as_ref().and_then(|snapshot| {
                let mut threads = snapshot.threads.iter();
                threads.find(|row| row.str("title") == Some(title))
            });
            if let (Some(row), Some(session)) = (row, server.connection.session()) {
                break (session.environment_id().to_owned(), row.clone(), session);
            }
        };
        let key = (environment_id, format!("native-composer-{}", stamp()));
        let create = json!({
            "type": "thread.create", "commandId": format!("create-{}", key.1),
            "createdBy": "user", "creationSource": "web",
            "threadId": key.1, "projectId": sample.str("projectId"),
            "title": format!("Native composer {}", stamp()),
            "modelSelection": sample.get("modelSelection"),
            "runtimeMode": sample.str("runtimeMode"),
            "interactionMode": sample.str("interactionMode"),
            "branch": null, "worktreePath": null,
        });
        let created = session.rpc().call(DISPATCH, create);
        server.runtime().block_on(created).unwrap();
        let mut live = Self {
            thread: server.store.open_thread(&key.1),
            screen: Screen::Thread {
                environment_id: key.0.clone(),
                thread_id: key.1.clone(),
            },
            ctx,
            server,
            composer: Composer::default(),
            key,
            started: Instant::now(),
        };
        live.until("the thread to load and rest", |live| {
            let info = live.composer.info();
            info.model_selection.is_some() && !info.running
        });
        live
    }

    fn frame(&mut self, events: Vec<Event>) {
        let input = RawInput {
            time: Some(self.started.elapsed().as_secs_f64()),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(700.0, 600.0))),
            focused: true,
            events,
            ..RawInput::default()
        };
        let theme = tokens(Theme::Light);
        let i18n = I18n::default();
        let cx = ViewContext {
            server: Some(&self.server),
            i18n: &i18n,
            tokens: &theme,
            preferences: &crate::views::settings::ClientSettings::default(),
            screen: &self.screen,
        };
        let composer = &mut self.composer;
        let mut output = self.ctx.run_ui(input, |ui| {
            CentralPanel::default().show(ui, |ui| composer.show(ui, &cx));
        });
        output.textures_delta.clear();
        std::thread::sleep(Duration::from_millis(16));
    }

    fn until(&mut self, what: &str, reached: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !reached(self) {
            assert!(
                Instant::now() < deadline,
                "waited too long for {what}; {:?}",
                self.composer.drafts[&self.key].notice
            );
            self.frame(Vec::new());
        }
    }

    fn enter(&mut self) {
        self.frame(vec![key(Key::Enter, true)]);
        self.frame(vec![key(Key::Enter, false)]);
    }

    fn click(&mut self, id: impl std::hash::Hash + std::fmt::Debug) {
        self.frame(Vec::new());
        let button = self.ctx.read_response(Id::unique(id)).unwrap();
        let pos = button.rect.center();
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
    }

    fn queued_texts(&self) -> Vec<String> {
        let info = self.composer.info();
        let texts = info.queue.runs.iter().filter_map(|run| run.text());
        texts.map(str::to_owned).collect()
    }

    fn draft(&self) -> &Draft {
        &self.composer.drafts[&self.key]
    }

    fn messages(&self) -> Vec<Message> {
        let state = self.thread.state();
        let rows = state
            .projection
            .iter()
            .flat_map(|held| held.messages.iter());
        rows.map(|row| Message {
            role: row.str("role").unwrap_or_default().to_owned(),
            text: row.str("text").unwrap_or_default().to_owned(),
            attachments: row.get("attachments").cloned().unwrap_or_default(),
        })
        .collect()
    }

    /// The message with this text and the reply after it, once its turn is over.
    fn answered(&mut self, prompt: &str) -> (Message, Message) {
        let find = |live: &Self| {
            let mut messages = live.messages().into_iter();
            let sent = messages.find(|message| message.text == prompt)?;
            let reply = messages.find(|message| message.role == "assistant")?;
            (!reply.text.is_empty()).then_some((sent, reply))
        };
        self.until("the reply", |live| {
            !live.composer.info().running && find(live).is_some()
        });
        let draft = self.draft();
        assert!(draft.text.is_empty() && draft.sending.is_none());
        assert_eq!(draft.notice, None);
        let (sent, reply) = find(self).unwrap();
        println!(
            "sent {prompt:?} {}, reply {:?}",
            sent.attachments, reply.text
        );
        assert_eq!(sent.role, "user");
        (sent, reply)
    }
}

fn stamp() -> u128 {
    let now = std::time::SystemTime::now();
    now.duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

#[test]
#[ignore = "needs a running server"]
fn a_sent_message_and_its_reply_show_in_the_thread() {
    let mut live = Live::like("Multi turn");
    let prompt = format!("Xin chào từ ô soạn tin {}", stamp());
    live.frame(vec![Event::Text(prompt.clone())]);
    live.enter();
    live.enter();
    live.answered(&prompt);
    let messages = live.messages();
    let copies = messages.iter().filter(|message| message.text == prompt);
    assert_eq!(copies.count(), 1);

    let prompt = format!("Kèm ảnh và tệp {}", stamp());
    let pixels = Arc::new(ColorImage::filled([32, 32], Color32::RED));
    live.frame(vec![
        Event::PasteImage(pixels),
        Event::Paste("dòng\n".repeat(20_000)),
    ]);
    live.until("the attachments", |live| {
        live.draft().attachments.len() == 2
    });
    live.frame(vec![Event::Text(prompt.clone())]);
    live.enter();
    let (sent, _) = live.answered(&prompt);
    assert_eq!(sent.attachments.as_array().map(Vec::len), Some(2));
}

#[test]
#[ignore = "needs a running server"]
fn a_mention_finds_a_file_in_the_project() {
    let mut live = Live::like("Multi turn");
    live.frame(vec![Event::Text("@readme".to_owned())]);
    live.until("the file list", |live| {
        live.composer.menu.accept().is_some()
    });
    live.enter();
    assert_eq!(live.draft().text, "[README.md](README.md) ");
}

#[test]
#[ignore = "needs a running server"]
fn stop_ends_a_real_turn() {
    let mut live = Live::like("Showcase");
    let prompt = format!("Dừng giữa chừng {}", stamp());
    live.frame(vec![Event::Text(prompt)]);
    live.enter();
    live.until("the turn to start", |live| {
        live.composer.info().active_run.is_some()
    });
    let run_id = live.composer.info().active_run.clone().unwrap();
    live.frame(Vec::new());
    live.click("composer-stop");
    assert!(live.composer.stopping.is_some());
    live.until("the turn to end", |live| !live.composer.info().running);
    let state = live.thread.state();
    let runs = &state.projection.as_ref().unwrap().runs;
    let run = runs.iter().find(|run| run.id() == run_id).unwrap();
    println!("stopped run ended as {:?}", run.str("status"));
    assert!(matches!(
        run.str("status"),
        Some("interrupted" | "cancelled")
    ));
    assert_eq!(live.draft().notice, None);
}

#[test]
#[ignore = "needs a running server"]
fn waiting_messages_can_be_rewritten_removed_and_recalled() {
    let mut live = Live::like("Showcase");
    let queue = |live: &mut Live, text: &str| {
        live.frame(vec![Event::Text(text.to_owned())]);
        let modifiers = Modifiers::CTRL | Modifiers::COMMAND;
        for pressed in [true, false] {
            live.frame(vec![Event::Key {
                key: Key::Enter,
                physical_key: Some(Key::Enter),
                pressed,
                repeat: false,
                modifiers,
            }]);
        }
        live.until("the send to go through", |live| {
            live.draft().sending.is_none()
        });
    };
    live.frame(vec![Event::Text("chạy".to_owned())]);
    live.enter();
    live.until("the turn to start", |live| {
        live.composer.info().active_run.is_some() && live.draft().sending.is_none()
    });
    queue(&mut live, "hai");
    queue(&mut live, "ba");
    live.until("the queue", |live| live.queued_texts() == ["hai", "ba"]);
    live.click(("queued-edit".to_owned(), 1usize));
    live.frame(Vec::new());
    live.frame(vec![Event::Text(" sửa".to_owned())]);
    let edited = live.composer.drafts[&live.composer.active_key()]
        .text
        .clone();
    assert!(live.composer.editing().is_some());
    live.enter();
    live.until("the edit to be saved", |live| {
        live.composer.editing().is_none() && live.queued_texts() == ["hai", edited.as_str()]
    });
    live.click(("queued-remove".to_owned(), 0usize));
    live.until("the removal", |live| {
        live.queued_texts() == [edited.as_str()]
    });
    live.click(("queued-send".to_owned(), 0usize));
    live.until("the message to leave the queue", |live| {
        live.queued_texts().is_empty()
    });
    println!("{edited:?} was sent on; {:?}", live.draft().notice);
    assert_eq!(live.draft().notice, None);
    live.until("the message in the timeline", |live| {
        let state = live.thread.state();
        let held = state.projection.iter();
        let mut items = held.flat_map(|held| held.visible_turn_items.iter());
        items.any(|row| row.item.str("text") == Some(&edited))
    });
    live.frame(vec![key(Key::ArrowUp, true)]);
    live.frame(vec![key(Key::ArrowUp, false)]);
    assert_eq!(live.draft().text, edited);
}

#[test]
#[ignore = "needs a running server"]
fn the_command_menus_answer_from_the_server() {
    let mut live = Live::like("Multi turn");
    live.frame(vec![Event::Text("/".to_owned())]);
    live.frame(Vec::new());
    println!("/ lists {:?}", live.composer.menu.labels());
    live.frame(vec![key(Key::Backspace, true), key(Key::Backspace, false)]);
    live.frame(vec![Event::Text("$".to_owned())]);
    for _ in 0..60 {
        live.frame(Vec::new());
    }
    println!("$ lists {:?}", live.composer.menu.labels());
    live.frame(vec![key(Key::Backspace, true), key(Key::Backspace, false)]);
    live.frame(vec![Event::Text("#".to_owned())]);
    for _ in 0..60 {
        live.frame(Vec::new());
    }
    assert!(live.composer.menu.is_open());
    println!("# lists {:?}", live.composer.menu.labels());
}

#[test]
#[ignore = "needs a running server"]
fn a_fresh_session_starts_with_the_next_message() {
    let mut live = Live::like("Multi turn");
    live.frame(vec![Event::Text("một".to_owned())]);
    live.enter();
    live.answered("một");
    live.frame(vec![Event::Text("/clear".to_owned())]);
    live.enter();
    let fresh = live.draft().fresh_session;
    println!("the server offers a fresh session: {fresh}");
    if !fresh {
        return;
    }
    live.frame(vec![Event::Text("hai".to_owned())]);
    live.enter();
    live.answered("hai");
    let state = live.thread.state();
    let runs = &state.projection.as_ref().unwrap().runs;
    let last = runs.iter().last().unwrap();
    assert_eq!(last.get("freshContext"), Some(&Value::Bool(true)));
}
