use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui::{
    self, Color32, ColorImage, DroppedFile, Event, FullOutput, ImeEvent, Key, Modifiers,
    OutputCommand, Panel, PointerButton, Pos2, RawInput, Rect, Shape, Vec2, ViewportId,
};
use ortres_client::connection::RpcError;
use ortres_client::thread_commands::{CommandError, QueuedAction};
use ortres_shared::composer_trigger::serialize_composer_file_link;
use serde_json::json;

use super::backend::{EditSubmission, Response};
use super::menu::{Catalog, Entry, ListTarget, NumberTarget, SearchTarget};
use super::*;
use crate::i18n::I18n;
use crate::window_shell::{Theme, tokens};

type Work = Box<dyn FnOnce() + Send>;

pub struct FakeBackend {
    pub connected: bool,
    local: bool,
    pub config: Arc<Value>,
    pub sent: RefCell<Vec<(Submission, Mailbox)>>,
    stops: RefCell<Vec<(StopTurn, Mailbox)>>,
    searches: RefCell<Vec<(SearchTarget, Mailbox)>>,
    pub scans: RefCell<Vec<(Catalog, i64, Mailbox)>>,
    pub lists: RefCell<Vec<(ListTarget, Mailbox)>>,
    pub numbers: RefCell<Vec<(NumberTarget, Mailbox)>>,
    pub queued: RefCell<Vec<(String, QueuedAction, Mailbox)>>,
    pub edits: RefCell<Vec<(EditSubmission, Mailbox)>>,
    pub responses: RefCell<Vec<(String, Response, Mailbox)>>,
    pub declines: RefCell<Vec<(Vec<String>, Mailbox)>>,
    /// The threads the responses went to.
    pub answered: RefCell<Vec<DraftKey>>,
    /// Work waits here while set.
    held_work: Option<RefCell<Vec<Work>>>,
}

impl Backend for FakeBackend {
    fn is_connected(&self) -> bool {
        self.connected
    }
    fn is_local(&self) -> bool {
        self.local
    }
    fn config(&self) -> Option<Arc<Value>> {
        Some(Arc::clone(&self.config))
    }
    fn send(&self, submission: Submission, mailbox: Mailbox) {
        self.sent.borrow_mut().push((submission, mailbox));
    }
    fn stop(&self, _key: DraftKey, stop: StopTurn, mailbox: Mailbox) {
        self.stops.borrow_mut().push((stop, mailbox));
    }
    fn search(&self, target: SearchTarget, mailbox: Mailbox) {
        self.searches.borrow_mut().push((target, mailbox));
    }
    fn scan(&self, catalog: Catalog, requested_at: i64, mailbox: Mailbox) {
        self.scans
            .borrow_mut()
            .push((catalog, requested_at, mailbox));
    }
    fn list_pull_requests(&self, target: ListTarget, mailbox: Mailbox) {
        self.lists.borrow_mut().push((target, mailbox));
    }
    fn pull_request(&self, target: NumberTarget, mailbox: Mailbox) {
        self.numbers.borrow_mut().push((target, mailbox));
    }
    fn queued(&self, _key: DraftKey, run_id: String, action: QueuedAction, mailbox: Mailbox) {
        self.queued.borrow_mut().push((run_id, action, mailbox));
    }
    fn save_edit(&self, edit: EditSubmission, mailbox: Mailbox) {
        self.edits.borrow_mut().push((edit, mailbox));
    }
    fn respond(&self, key: DraftKey, request_id: String, response: Response, mailbox: Mailbox) {
        self.answered.borrow_mut().push(key);
        let mut responses = self.responses.borrow_mut();
        responses.push((request_id, response, mailbox));
    }
    fn decline(&self, _key: DraftKey, request_ids: Vec<String>, mailbox: Mailbox) {
        self.declines.borrow_mut().push((request_ids, mailbox));
    }
    fn run_blocking(&self, work: Work) {
        match &self.held_work {
            Some(held) => held.borrow_mut().push(work),
            None => work(),
        }
    }
}

pub struct Window {
    pub ctx: egui::Context,
    pub composer: Composer,
    pub backend: FakeBackend,
    pub screen: Screen,
    i18n: I18n,
    time: f64,
}

pub fn thread(id: &str) -> Screen {
    Screen::Thread {
        environment_id: "env".to_owned(),
        thread_id: id.to_owned(),
    }
}

fn key_event(key: Key, modifiers: Modifiers, pressed: bool, repeat: bool) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat,
        modifiers,
    }
}

pub fn press(key: Key) -> Event {
    key_event(key, Modifiers::NONE, true, false)
}

pub fn release(key: Key) -> Event {
    key_event(key, Modifiers::NONE, false, false)
}

pub fn text(text: &str) -> Event {
    Event::Text(text.to_owned())
}

fn preedit(text: &str) -> Event {
    Event::Ime(ImeEvent::Preedit {
        text: text.to_owned(),
        active_range_chars: None,
    })
}

fn commit(text: &str) -> Event {
    Event::Ime(ImeEvent::Commit(text.to_owned()))
}

#[derive(Debug)]
struct Dropped(PathBuf);

impl DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|error| error.to_string())
    }
}

impl Window {
    pub fn new() -> Self {
        let mut window = Self {
            ctx: egui::Context::default(),
            composer: Composer::default(),
            backend: FakeBackend {
                connected: true,
                local: true,
                config: Arc::new(json!({
                    "environment": {"capabilities": {"fileAttachments": {"maxUploadBytes": 1000000}}},
                    "providers": [{"instanceId": "codex", "driver": "codex", "enabled": true,
                        "installed": true, "status": "ready", "displayName": "Codex",
                        "models": [
                            {"slug": "gpt-sol", "name": "GPT Sol"},
                            {"slug": "old", "name": "Old Sol", "isLegacy": true},
                        ]}],
                })),
                sent: RefCell::default(),
                stops: RefCell::default(),
                searches: RefCell::default(),
                scans: RefCell::default(),
                lists: RefCell::default(),
                numbers: RefCell::default(),
                queued: RefCell::default(),
                edits: RefCell::default(),
                responses: RefCell::default(),
                declines: RefCell::default(),
                answered: RefCell::default(),
                held_work: None,
            },
            screen: thread("a"),
            i18n: I18n::default(),
            time: 0.0,
        };
        window.settle();
        window
    }

    fn run(&mut self, input: RawInput) -> FullOutput {
        self.time += 0.02;
        let input = RawInput {
            time: Some(self.time),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(700.0, 600.0))),
            focused: true,
            ..input
        };
        let theme = tokens(Theme::Light);
        let (composer, backend) = (&mut self.composer, &self.backend);
        let cx = ViewContext {
            server: None,
            i18n: &self.i18n,
            tokens: &theme,
            preferences: &crate::views::settings::ClientSettings::default(),
            screen: &self.screen,
        };
        let mut output = self.ctx.run_ui(input, |ui| {
            // As the window places it: the panel's height follows what the composer needs.
            Panel::bottom("composer").show(ui, |ui| {
                let Screen::Thread {
                    environment_id,
                    thread_id,
                } = cx.screen
                else {
                    panic!("not a thread");
                };
                composer.open(ui, (environment_id.clone(), thread_id.clone()));
                if let Some(opened) = &mut composer.opened
                    && opened.info.model_selection.is_none()
                {
                    let info = Arc::make_mut(&mut opened.info);
                    info.model_selection = Some(json!({"model": "m"}));
                    info.can_steer = true;
                    opened.cwd = Some("/work".to_owned());
                }
                composer.show_open(ui, &cx, Some(backend));
            });
        });
        output.textures_delta.clear();
        output
    }

    fn events(&mut self, events: Vec<Event>) -> FullOutput {
        self.run(RawInput {
            events,
            ..RawInput::default()
        })
    }

    /// Runs the frames egui asks for right away.
    pub fn settle(&mut self) -> FullOutput {
        for _ in 0..20 {
            let output = self.events(Vec::new());
            if output.viewport_output[&ViewportId::ROOT].repaint_delay > Duration::ZERO {
                return output;
            }
        }
        panic!("keeps repainting");
    }

    pub fn feed(&mut self, events: Vec<Event>) {
        self.events(events);
        self.settle();
    }

    pub fn chord(&mut self, key: Key, modifiers: Modifiers) {
        self.run(RawInput {
            events: vec![key_event(key, modifiers, true, false)],
            ..RawInput::default()
        });
        self.events(vec![key_event(key, modifiers, false, false)]);
        self.settle();
    }

    fn drop_file(&mut self, path: PathBuf) {
        self.run(RawInput {
            dropped_files: vec![Arc::new(Dropped(path))],
            ..RawInput::default()
        });
        self.settle();
    }

    pub fn click(&mut self, id: impl std::hash::Hash + std::fmt::Debug) {
        let pos = self
            .ctx
            .read_response(Id::unique(id))
            .expect("on screen")
            .rect
            .center();
        self.events(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.events(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.settle();
    }

    /// Where the panel starts.
    fn composer_top(&mut self) -> f32 {
        let output = self.settle();
        let card = crate::views::color(tokens(Theme::Light).card);
        let frame = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                Shape::Rect(shape) if shape.fill == card => Some(shape.rect.top()),
                _ => None,
            });
        frame.expect("the box")
    }

    pub fn wait(&mut self, seconds: f64) {
        self.time += seconds;
        self.settle();
    }

    pub fn key(&self) -> DraftKey {
        self.composer.opened.as_ref().unwrap().key.clone()
    }

    pub fn draft(&self) -> &Draft {
        &self.composer.drafts[&self.key()]
    }

    pub fn info(&mut self) -> &mut ThreadInfo {
        Arc::make_mut(&mut self.composer.opened.as_mut().unwrap().info)
    }

    pub fn notice(&self) -> String {
        self.draft()
            .notice
            .as_ref()
            .map(|notice| notice.text(&self.i18n))
            .unwrap_or_default()
    }

    pub fn sent(&self) -> Vec<String> {
        let sent = self.backend.sent.borrow();
        sent.iter()
            .map(|(message, _)| message.text.clone())
            .collect()
    }

    pub fn answer_send(&mut self, result: Result<(), CommandError>) {
        let (submission, mailbox) = self.backend.sent.borrow_mut().remove(0);
        mailbox.post(Reply::Sent {
            key: submission.key,
            result,
        });
        self.settle();
    }

    fn answer_search(&mut self, paths: &[&str]) {
        let (target, mailbox) = self.backend.searches.borrow_mut().remove(0);
        mailbox.post(Reply::Found {
            target,
            result: Ok(paths
                .iter()
                .map(|path| Entry {
                    path: (*path).to_owned(),
                    is_directory: false,
                })
                .collect()),
        });
        self.settle();
    }
}

pub fn shows(output: &FullOutput, wanted: &str) -> bool {
    output.shapes.iter().any(|clipped| {
        matches!(&clipped.shape, Shape::Text(shape) if shape.galley.text().contains(wanted))
    })
}

#[test]
fn enter_sends_and_empties_the_box() {
    let mut window = Window::new();
    window.feed(vec![text("xin chào")]);
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert_eq!(window.sent(), ["xin chào"]);
    assert_eq!(window.draft().text, "");
    let sent = window.backend.sent.borrow();
    assert_eq!(sent[0].0.mode, ComposerDispatchMode::Auto);
    assert_eq!(sent[0].0.title_seed, "xin chào");
    assert_eq!(sent[0].0.model_selection, json!({"model": "m"}));
}

#[test]
fn a_double_enter_sends_once() {
    for frames in [
        vec![vec![
            press(Key::Enter),
            release(Key::Enter),
            press(Key::Enter),
        ]],
        vec![vec![press(Key::Enter)], vec![press(Key::Enter)]],
        vec![
            vec![press(Key::Enter)],
            vec![key_event(Key::Enter, Modifiers::NONE, true, true)],
        ],
    ] {
        let mut window = Window::new();
        window.feed(vec![text("một")]);
        for frame in frames {
            window.events(frame);
        }
        window.settle();
        assert_eq!(window.sent(), ["một"]);
        assert_eq!(window.draft().text, "");
    }
}

#[test]
fn a_second_message_waits_until_the_first_is_through() {
    let mut window = Window::new();
    window.feed(vec![text("một")]);
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    window.feed(vec![text("hai")]);
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert_eq!(window.sent(), ["một"]);
    assert_eq!(window.draft().text, "hai");
    assert!(
        window
            .notice()
            .starts_with("Still sending your previous message.")
    );
    window.answer_send(Ok(()));
    assert_eq!(window.notice(), "");
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert_eq!(window.sent(), ["hai"]);
}

#[test]
fn shift_enter_breaks_the_line_and_continues_a_list() {
    let mut window = Window::new();
    window.feed(vec![text("một")]);
    window.chord(Key::Enter, Modifiers::SHIFT);
    window.feed(vec![text("- hai")]);
    window.chord(Key::Enter, Modifiers::SHIFT);
    window.feed(vec![text("ba")]);
    assert_eq!(window.draft().text, "một\n- hai\n- ba");
    window.feed(vec![press(Key::Tab)]);
    assert_eq!(window.draft().text, "một\n- hai\n  - ba");
    window.chord(Key::Tab, Modifiers::SHIFT);
    window.feed(vec![text("!")]);
    assert_eq!(window.draft().text, "một\n- hai\n- ba!");
    assert!(window.sent().is_empty());
}

#[test]
fn the_box_grows_with_its_text_up_to_a_limit() {
    let mut window = Window::new();
    let height = |window: &Window| {
        let id = editor_id(&window.key());
        window.ctx.read_response(id).unwrap().rect.height()
    };
    let empty = height(&window);
    window.feed(vec![Event::Paste("a\nb\nc\nd\ne".to_owned())]);
    let five = height(&window);
    assert!(five > empty * 2.0, "{empty} {five}");
    window.feed(vec![Event::Paste("\nx".repeat(60))]);
    let full = height(&window);
    let button = window
        .ctx
        .read_response(Id::unique("composer-send"))
        .unwrap()
        .rect;
    assert!(button.bottom() < 600.0, "{button:?}");
    let top = window.composer_top();
    assert!((300.0..360.0).contains(&top), "{top} {full}");
    window.feed(vec![press(Key::Enter)]);
    assert!(window.composer_top() > 480.0);
}

#[test]
fn unikey_backspace_and_text_reach_the_box_in_order() {
    // Telex "tiếng việt" as Unikey types it: it erases what it corrects, then sends the letter.
    let steps = |batch: bool| {
        let mut events = Vec::new();
        for (erase, insert) in [
            (0, "t"),
            (0, "i"),
            (0, "e"),
            (1, "ê"),
            (0, "n"),
            (0, "g"),
            (3, "ếng"),
            (0, " "),
            (0, "v"),
            (0, "i"),
            (0, "e"),
            (1, "ê"),
            (0, "t"),
            (2, "ệt"),
        ] {
            for _ in 0..erase {
                events.extend([press(Key::Backspace), release(Key::Backspace)]);
            }
            events.push(text(insert));
        }
        events.push(press(Key::Enter));
        if batch {
            vec![events]
        } else {
            events.into_iter().map(|event| vec![event]).collect()
        }
    };
    for batch in [false, true] {
        let mut window = Window::new();
        for frame in steps(batch) {
            window.events(frame);
        }
        window.settle();
        assert_eq!(window.sent(), ["tiếng việt"], "one batch: {batch}");
    }
}

#[test]
fn enter_during_composition_does_not_send() {
    let mut window = Window::new();
    window.feed(vec![preedit("vie")]);
    window.feed(vec![preedit("việ")]);
    assert_eq!(window.draft().text, "việ");
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert!(window.sent().is_empty());
    // The Enter that confirms the text can arrive beside it.
    window.feed(vec![preedit(""), commit("việt"), press(Key::Enter)]);
    assert!(window.sent().is_empty());
    assert_eq!(window.draft().text, "việt");
    window.feed(vec![release(Key::Enter)]);
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert_eq!(window.sent(), ["việt"]);
}

#[test]
fn an_input_method_can_replace_the_word_it_composes() {
    let mut window = Window::new();
    for word in ["d", "dd", "đ", "đu", "đuo", "đươ", "đươn", "đươ\u{300}ng"] {
        window.feed(vec![preedit(word)]);
    }
    window.feed(vec![preedit(""), commit("đường")]);
    window.feed(vec![text(" ")]);
    window.feed(vec![preedit("x")]);
    window.feed(vec![preedit(""), commit("")]);
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert_eq!(window.sent(), ["đường"]);
}

#[test]
fn a_mention_lists_files_and_models_and_enter_accepts() {
    let mut window = Window::new();
    window.events(vec![text("xem @sol")]);
    window.events(Vec::new());
    assert!(window.backend.searches.borrow().is_empty());
    window.wait(0.2);
    assert_eq!(
        window.backend.searches.borrow()[0].0,
        SearchTarget {
            cwd: "/work".to_owned(),
            query: "sol".to_owned()
        }
    );
    window.answer_search(&["src/solve me.ts", "docs/sol.md"]);
    let output = window.settle();
    assert!(shows(&output, "GPT Sol") && !shows(&output, "Old Sol"));
    assert!(shows(&output, "solve me.ts") && shows(&output, "src"));
    window.feed(vec![press(Key::ArrowDown)]);
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert_eq!(window.draft().text, "xem [solve me.ts](src/solve%20me.ts) ");
    assert!(window.sent().is_empty());
    window.feed(vec![text("@sol")]);
    window.feed(vec![press(Key::Tab)]);
    assert_eq!(
        window.draft().text,
        "xem [solve me.ts](src/solve%20me.ts) model:codex/gpt-sol "
    );
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert_eq!(window.sent().len(), 1);
}

#[test]
fn a_mention_can_be_clicked_or_dismissed() {
    let mut window = Window::new();
    window.feed(vec![text("@read")]);
    window.wait(0.2);
    window.answer_search(&["README.md"]);
    window.click(("composer-menu-row", 0usize));
    assert_eq!(window.draft().text, "[README.md](README.md) ");
    window.feed(vec![text("@read")]);
    window.wait(0.2);
    window.answer_search(&["README.md"]);
    window.feed(vec![press(Key::Escape)]);
    assert!(!window.composer.menu.is_open());
    // Escape closed the menu, not the box.
    window.feed(vec![text("x")]);
    assert_eq!(window.draft().text, "[README.md](README.md) @readx");
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert_eq!(window.sent(), ["[README.md](README.md) @readx"]);
}

#[test]
fn files_for_an_older_query_are_not_accepted() {
    let mut window = Window::new();
    window.feed(vec![text("@re")]);
    window.wait(0.2);
    window.answer_search(&["README.md"]);
    window.feed(vec![text("q"), press(Key::Enter)]);
    assert_eq!(window.draft().text, "@req");
    assert!(window.sent().is_empty());
}

#[test]
fn a_large_paste_becomes_a_file_unless_asked_to_stay() {
    let large = "dòng\n".repeat(20_000);
    let mut window = Window::new();
    window.feed(vec![Event::Paste("ngắn".to_owned())]);
    assert_eq!(window.draft().text, "ngắn");
    window.feed(vec![Event::Paste(large.clone())]);
    assert_eq!(window.draft().text, "ngắn");
    let held = &window.draft().attachments[0];
    assert_eq!(held.name, "pasted-text.txt");
    assert!(held.pasted_text && !held.is_image);
    assert_eq!(*held.bytes, large.as_bytes());
    assert!(
        window
            .notice()
            .starts_with("Large paste attached as pasted-text.txt\n")
    );

    let mut window = Window::new();
    let chord = Modifiers::CTRL | Modifiers::SHIFT | Modifiers::COMMAND;
    let output = window.run(RawInput {
        events: vec![key_event(Key::V, chord, true, false)],
        ..RawInput::default()
    });
    let commands = &output.viewport_output[&ViewportId::ROOT].commands;
    assert!(commands.contains(&ViewportCommand::RequestPaste));
    window.feed(vec![Event::Paste(large.clone())]);
    assert_eq!(window.draft().text, large);
    window.feed(vec![Event::Paste(large)]);
    assert_eq!(window.draft().attachments.len(), 1);
}

#[test]
fn a_pasted_image_shows_a_tile_that_can_be_removed() {
    let mut window = Window::new();
    let pixels = Arc::new(ColorImage::filled([64, 64], Color32::GREEN));
    window.feed(vec![Event::PasteImage(Arc::clone(&pixels))]);
    window.feed(vec![Event::PasteImage(pixels)]);
    // The same image twice is one attachment.
    assert_eq!(window.draft().attachments.len(), 1);
    let id = window.draft().attachments[0].id;
    assert!(window.draft().attachments[0].thumbnail.is_some());
    // A new window starts without the pictures of the closed one and draws them again.
    window.feed(Vec::new());
    assert!(window.composer.textures.contains_key(&id));
    window.composer.detach();
    assert!(window.composer.textures.is_empty());
    window.feed(Vec::new());
    assert!(window.composer.textures.contains_key(&id));
    window.click(("composer-remove", id));
    assert!(window.draft().attachments.is_empty());
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert!(window.sent().is_empty());
}

#[test]
fn dropped_files_attach_and_a_folder_becomes_a_link() {
    let folder = std::env::temp_dir().join(format!("ortres-drop-{}", std::process::id()));
    std::fs::create_dir_all(folder.join("thư mục")).unwrap();
    std::fs::write(folder.join("ghi chú.txt"), "abc").unwrap();
    let mut window = Window::new();
    window.drop_file(folder.join("ghi chú.txt"));
    assert_eq!(window.draft().attachments[0].name, "ghi chú.txt");
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    let expected = serialize_composer_file_link(&folder.join("thư mục").to_string_lossy());
    {
        let sent = window.backend.sent.borrow();
        assert_eq!(sent[0].0.text, ATTACHMENT_ONLY_BOOTSTRAP_PROMPT);
        assert_eq!(sent[0].0.title_seed, "File: ghi chú.txt");
        assert_eq!(*sent[0].0.attachments[0].bytes, b"abc");
    }
    window.drop_file(folder.join("thư mục"));
    assert_eq!(window.draft().text, format!("{expected} "));
    window.backend.local = false;
    window.drop_file(folder.join("thư mục"));
    assert!(
        window
            .notice()
            .starts_with("Folders can only be referenced")
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_send_waits_for_files_that_are_still_being_read() {
    let mut window = Window::new();
    window.backend.held_work = Some(RefCell::default());
    window.feed(vec![text("ảnh")]);
    let pixels = Arc::new(ColorImage::filled([8, 8], Color32::RED));
    window.feed(vec![Event::PasteImage(pixels)]);
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert!(window.sent().is_empty());
    assert_eq!(window.draft().text, "ảnh");
    let work = window.backend.held_work.take().unwrap().into_inner();
    work.into_iter().for_each(|work| work());
    window.settle();
    assert_eq!(window.sent(), ["ảnh"]);
    assert_eq!(window.backend.sent.borrow()[0].0.attachments.len(), 1);
}

#[test]
fn a_failed_send_keeps_the_text_and_says_why() {
    let mut window = Window::new();
    let pixels = Arc::new(ColorImage::filled([8, 8], Color32::RED));
    window.feed(vec![Event::PasteImage(pixels)]);
    window.feed(vec![text("một")]);
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    window.feed(vec![text("hai")]);
    let refusal = RpcError::Fail(json!({"message": "Thread is archived."}));
    window.answer_send(Err(refusal.into()));
    assert_eq!(window.draft().text, "hai\n\nmột");
    assert_eq!(window.draft().attachments.len(), 1);
    let output = window.settle();
    assert!(shows(&output, "Thread is archived."));
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert_eq!(window.sent(), ["hai\n\nmột"]);
}

#[test]
fn nothing_is_lost_while_disconnected() {
    let mut window = Window::new();
    window.backend.connected = false;
    window.feed(vec![text("một")]);
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    assert!(window.sent().is_empty());
    assert_eq!(window.draft().text, "một");
    assert!(
        window
            .notice()
            .starts_with("Not connected: message not sent")
    );
    window.click("composer-dismiss");
    assert_eq!(window.notice(), "");
}

#[test]
fn commands_of_the_web_app_and_overlong_prompts_are_not_sent() {
    for prompt in [
        "/side hỏi",
        "/usage-limits",
        &"a".repeat(MAX_INPUT_CHARS + 2),
    ] {
        let mut window = Window::new();
        let chord = Modifiers::CTRL | Modifiers::SHIFT | Modifiers::COMMAND;
        window.chord(Key::V, chord);
        window.feed(vec![Event::Paste(prompt.to_owned())]);
        window.feed(vec![press(Key::Enter), release(Key::Enter)]);
        assert!(window.sent().is_empty());
        assert_eq!(window.draft().text, prompt);
        assert_ne!(window.notice(), "");
    }
    assert_eq!(
        length_notice(&"a".repeat(MAX_INPUT_CHARS + 2))
            .unwrap()
            .text(&I18n::default()),
        "Prompt is 2 characters over the 120,000-character limit. Shorten or split it before sending."
    );
    assert_eq!(length_notice(&"a".repeat(MAX_INPUT_CHARS)), None);
}

#[test]
fn a_message_during_a_run_steers_and_ctrl_enter_queues() {
    let mode = |can_steer: bool, modifiers: Modifiers| {
        let mut window = Window::new();
        window.info().running = true;
        window.info().active_run = Some("run".to_owned());
        window.info().can_steer = can_steer;
        window.feed(vec![text("một")]);
        window.chord(Key::Enter, modifiers);
        window.backend.sent.borrow()[0].0.mode
    };
    let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
    assert_eq!(mode(true, Modifiers::NONE), ComposerDispatchMode::Steer);
    assert_eq!(mode(true, ctrl), ComposerDispatchMode::Queue);
    assert_eq!(mode(false, Modifiers::NONE), ComposerDispatchMode::Queue);
}

#[test]
fn stop_ends_the_run_and_is_offered_again_when_it_does_not_end() {
    let mut window = Window::new();
    window.info().running = true;
    window.info().active_run = Some("run".to_owned());
    window.settle();
    window.click("composer-stop");
    window.click("composer-stop");
    assert_eq!(window.backend.stops.borrow().len(), 1);
    assert_eq!(
        window.backend.stops.borrow()[0].0,
        StopTurn::Run("run".to_owned())
    );
    let output = window.settle();
    assert!(shows(&output, "Stopping…"));
    window.wait(11.0);
    window.click("composer-stop");
    assert_eq!(window.backend.stops.borrow().len(), 2);
    let (_, mailbox) = window.backend.stops.borrow_mut().remove(1);
    mailbox.post(Reply::Stopped {
        key: window.key(),
        result: Err(CommandError::NotConnected),
    });
    window.settle();
    assert!(
        window
            .notice()
            .starts_with("Failed to interrupt the current turn.")
    );
}

#[test]
fn every_thread_keeps_its_own_draft() {
    let mut window = Window::new();
    window.feed(vec![text("của a")]);
    window.screen = thread("b");
    window.settle();
    window.feed(vec![text("của b")]);
    assert_eq!(window.draft().text, "của b");
    window.screen = thread("a");
    window.settle();
    window.feed(vec![text("!")]);
    assert_eq!(window.draft().text, "của a!");
    // A failure belongs to the thread it was sent from.
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
    window.screen = thread("b");
    window.settle();
    window.answer_send(Err(CommandError::NotConnected));
    assert_eq!(window.draft().text, "của b");
    assert_eq!(window.notice(), "");
    window.screen = thread("a");
    window.settle();
    assert_eq!(window.draft().text, "của a!");
}

#[test]
fn an_idle_box_does_not_repaint() {
    let mut window = Window::new();
    window.feed(vec![text("một")]);
    window.wait(2.0);
    let output = window.settle();
    let delay = output.viewport_output[&ViewportId::ROOT].repaint_delay;
    assert_eq!(delay, Duration::MAX);
}

#[test]
fn cut_and_undo_still_work() {
    let mut window = Window::new();
    window.feed(vec![text("một hai")]);
    window.wait(2.0);
    let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
    window.chord(Key::A, ctrl);
    let output = window.events(vec![Event::Cut]);
    let copied = output
        .platform_output
        .commands
        .iter()
        .any(|command| matches!(command, OutputCommand::CopyText(text) if text == "một hai"));
    assert!(copied);
    assert_eq!(window.draft().text, "");
    window.wait(2.0);
    window.chord(Key::Z, ctrl);
    assert_eq!(window.draft().text, "một hai");
}

#[test]
fn the_send_shortcut_setting_decides_what_enter_does() {
    let enter = || vec![press(Key::Enter), release(Key::Enter)];
    let mut window = Window::new();
    window.composer.send_shortcut = SendShortcut::ModEnter;
    window.feed(vec![text("one")]);
    window.feed(enter());
    assert!(window.sent().is_empty());
    assert_eq!(window.draft().text, "one\n");
    window.chord(Key::Enter, Modifiers::CTRL | Modifiers::COMMAND);
    assert_eq!(window.sent().len(), 1);

    let mut window = Window::new();
    window.composer.send_shortcut = SendShortcut::ModEnterMultiline;
    window.feed(vec![text("one")]);
    window.feed(enter());
    assert_eq!(window.sent().len(), 1);
}
