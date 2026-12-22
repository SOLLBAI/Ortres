//! The composer against a running server, which `ORTRES_TEST_SERVER` and
//! `ORTRES_TEST_TOKEN_FILE` name. They send messages, so point them at a sample server.

use std::time::{Duration, Instant};

use eframe::egui::{
    CentralPanel, Color32, ColorImage, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect,
    Vec2,
};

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

struct Message {
    role: String,
    text: String,
    attachments: Value,
}

impl Live {
    /// Opens the sample thread with this title.
    fn open(title: &str) -> Self {
        let variable = |name: &str| std::env::var(name).expect(name);
        let target = ServerTarget {
            address: variable("ORTRES_TEST_SERVER"),
            token_file: variable("ORTRES_TEST_TOKEN_FILE").into(),
        };
        let ctx = Context::default();
        let server = Server::open(&target, &ctx).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let key = loop {
            assert!(Instant::now() < deadline, "no thread {title:?}");
            std::thread::sleep(Duration::from_millis(20));
            let shell = server.store.shell();
            let row = shell.snapshot.as_ref().and_then(|snapshot| {
                let mut threads = snapshot.threads.iter();
                threads.find(|row| row.str("title") == Some(title))
            });
            if let (Some(row), Some(session)) = (row, server.connection.session()) {
                break (session.environment_id().to_owned(), row.id().to_owned());
            }
        };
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
    let mut live = Live::open("Multi turn");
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
    let mut live = Live::open("Multi turn");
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
    let mut live = Live::open("Showcase");
    let prompt = format!("Dừng giữa chừng {}", stamp());
    live.frame(vec![Event::Text(prompt)]);
    live.enter();
    live.until("the turn to start", |live| {
        live.composer.info().active_run.is_some()
    });
    let run_id = live.composer.info().active_run.unwrap();
    live.frame(Vec::new());
    let button = live.ctx.read_response(Id::unique("composer-stop")).unwrap();
    let pos = button.rect.center();
    live.frame(vec![Event::PointerMoved(pos)]);
    for pressed in [true, false] {
        live.frame(vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }]);
    }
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
