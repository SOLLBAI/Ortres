use std::cell::RefCell;
use std::sync::mpsc::Sender;

use eframe::egui::{Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2};
use serde_json::{Value, json};

use super::search::{Hit, Reply};
use super::*;
use crate::i18n::I18n;
use crate::unported::{Screen, SettingsSection};
use crate::views::settings::ClientSettings;
use crate::window_shell::{Theme, tokens};

fn thread(id: &str, project: &str, title: &str, at: &str) -> Row {
    Row::from(json!({
        "id": id, "projectId": project, "title": title, "branch": null,
        "createdAt": at, "updatedAt": at, "latestUserMessageAt": at,
        "archivedAt": null, "lineage": { "relationshipToParent": null },
    }))
}

fn snapshot() -> ShellSnapshot {
    let project = |id: &str, title: &str| {
        Row::from(json!({ "id": id, "title": title, "workspaceRoot": format!("/work/{id}") }))
    };
    let mut archived = thread("t9", "p1", "Archived login", "2026-01-09T00:00:00.000Z");
    let mut value = archived.value().clone();
    value["archivedAt"] = Value::from("2026-01-10T00:00:00.000Z");
    archived = Row::from(value);
    ShellSnapshot {
        older_settled: None,
        removals: 0,
        sequence: 1,
        projects: Arc::new(vec![project("p1", "Website"), project("p2", "Server")]),
        threads: Arc::new(vec![
            thread("t1", "p1", "Fix the login form", "2026-01-01T00:00:00.000Z"),
            thread("t2", "p1", "Write docs", "2026-01-03T00:00:00.000Z"),
            thread("t3", "p2", "Speed up startup", "2026-01-02T00:00:00.000Z"),
            archived,
        ]),
    }
}

fn hit(thread_id: &str, snippet: &str) -> Hit {
    Hit {
        thread_id: thread_id.to_owned(),
        snippet: snippet.to_owned(),
        quality: Some(1.0),
        hits: Some(1.0),
        created_at: None,
    }
}

fn corpus(screen: &Screen) -> Corpus {
    let snapshot = snapshot();
    Corpus::build(&Sources {
        i18n: &I18n::default(),
        bindings: &[],
        context: WhenContext::default(),
        shell: Some(("env", &snapshot)),
        screen,
        now_ms: 1_767_700_000_000,
    })
}

fn titles(groups: &[Group]) -> Vec<(&str, Vec<&str>)> {
    groups
        .iter()
        .map(|group| {
            let titles = group.items.iter().map(|item| item.title.as_str()).collect();
            (group.label.as_str(), titles)
        })
        .collect()
}

fn thread_action(id: &str) -> Action {
    Action::Open(Screen::Thread {
        environment_id: "env".to_owned(),
        thread_id: id.to_owned(),
    })
}

#[test]
fn lists_actions_and_recent_threads_without_the_open_one() {
    let open = Screen::Thread {
        environment_id: "env".to_owned(),
        thread_id: "t2".to_owned(),
    };
    let rows = corpus(&open).search(&I18n::default(), "", &[]);
    assert_eq!(
        titles(&rows),
        [
            (
                "Actions",
                vec![
                    "New thread",
                    "Open changes",
                    "Change appearance",
                    "Open settings"
                ]
            ),
            (
                "Recent Threads",
                vec!["Speed up startup", "Fix the login form"]
            ),
        ]
    );
}

#[test]
fn searches_titles_projects_and_commands() {
    let corpus = corpus(&Screen::Home);
    let i18n = I18n::default();
    let rows = corpus.search(&i18n, "login", &[]);
    assert_eq!(titles(&rows), [("Threads", vec!["Fix the login form"])]);
    let rows = corpus.search(&i18n, "server", &[]);
    let project = rows
        .iter()
        .find(|group| group.label == "Projects")
        .expect("the project");
    assert_eq!(project.items[0].action, thread_action("t3"));
    let rows = corpus.search(&i18n, ">settings", &[]);
    assert_eq!(titles(&rows), [("Actions", vec!["Open settings"])]);
    assert!(corpus.search(&i18n, "zzzzzz", &[]).is_empty());
}

#[test]
fn message_matches_follow_and_skip_listed_and_unknown_threads() {
    let hits = [
        hit("t1", "the login token"),
        hit("t3", "token refresh"),
        hit("gone", "token"),
    ];
    let rows = corpus(&Screen::Home).search(&I18n::default(), "token", &hits);
    let messages = rows.last().expect("messages");
    assert_eq!(messages.label, "In messages");
    let found: Vec<_> = messages
        .items
        .iter()
        .map(|item| (item.title.as_str(), item.detail.as_str()))
        .collect();
    assert_eq!(found.len(), 2);
    assert!(found.contains(&("Speed up startup", "token refresh")));
    // A title match keeps the thread out of the message rows.
    let rows = corpus(&Screen::Home).search(&I18n::default(), "login", &hits[..1]);
    assert_eq!(titles(&rows), [("Threads", vec!["Fix the login form"])]);
}

/// Records each request and lets the test answer it.
#[derive(Default)]
struct Server {
    sent: RefCell<Vec<(String, Sender<Reply>)>>,
}

impl Server {
    fn send(&self, query: &str) -> Flight {
        let (answer, reply) = mpsc::channel();
        self.sent.borrow_mut().push((query.to_owned(), answer));
        Flight { reply, task: None }
    }

    fn answer(&self, index: usize, reply: Reply) -> bool {
        self.sent.borrow()[index].1.send(reply).is_ok()
    }
}

#[test]
fn waits_for_typing_to_pause_and_ignores_late_answers() {
    let server = Server::default();
    let send = |query: &str| server.send(query);
    let send: &dyn Fn(&str) -> Flight = &send;
    let mut search = MessageSearch::default();
    assert!(search.update("tok", 0.0, Some(send)).is_some());
    assert!(search.update("toke", 0.05, Some(send)).is_some());
    assert!(server.sent.borrow().is_empty());
    assert!(search.update("toke", 0.2, Some(send)).is_none());
    assert!(search.is_pending("toke"));
    search.update("token", 0.3, Some(send));
    search.update("token", 0.5, Some(send));
    // The older request was given up, so its answer has nowhere to go.
    assert!(!server.answer(0, Ok(vec![hit("t1", "old")])));
    assert!(server.answer(1, Ok(vec![hit("t2", "new")])));
    search.update("token", 0.6, Some(send));
    let (query, hits) = search.visible("token").expect("results");
    assert_eq!((query, hits[0].snippet.as_str()), ("token", "new"));
    assert!(!search.is_pending("token"));
    // A refinement keeps the rows until its own answer; another query clears them.
    assert!(search.visible("tokens").is_some());
    assert!(search.visible("login").is_none());
}

#[test]
fn keeps_a_failure_and_asks_nothing_for_short_words() {
    let server = Server::default();
    let send = |query: &str| server.send(query);
    let send: &dyn Fn(&str) -> Flight = &send;
    let mut search = MessageSearch::default();
    search.update("ab", 0.0, Some(send));
    search.update("ab", 1.0, Some(send));
    assert!(server.sent.borrow().is_empty());
    assert!(!search.is_pending("ab"));
    search.update("token", 2.0, Some(send));
    search.update("token", 2.2, Some(send));
    server.answer(0, Err("boom".to_owned()));
    search.update("token", 2.3, Some(send));
    search.update("token", 9.0, Some(send));
    assert_eq!(search.failure("token"), Some("boom"));
    assert_eq!(server.sent.borrow().len(), 1);
}

#[test]
fn cuts_long_queries_to_what_the_server_accepts() {
    let long = "a".repeat(250);
    assert_eq!(search::server_query(&long).len(), 200);
    assert_eq!(search::server_query("  token  "), "token");
}

struct Window {
    ctx: egui::Context,
    palette: Palette,
    shortcuts: Shortcuts,
    i18n: I18n,
    snapshot: ShellSnapshot,
    server: Server,
    time: f64,
}

impl Window {
    fn new() -> Self {
        let ctx = egui::Context::default();
        let mut window = Self {
            ctx,
            palette: Palette::default(),
            shortcuts: Shortcuts::default(),
            i18n: I18n::default(),
            snapshot: snapshot(),
            server: Server::default(),
            time: 0.0,
        };
        window.palette.open(&window.ctx);
        window.frame(Vec::new());
        window.frame(Vec::new());
        window
    }

    fn frame(&mut self, events: Vec<Event>) -> (Option<Action>, egui::FullOutput) {
        self.time += 0.2;
        let input = RawInput {
            events,
            time: Some(self.time),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        };
        let tokens = tokens(Theme::Light);
        let mut action = None;
        let server = &self.server;
        let send = |query: &str| server.send(query);
        let send: &dyn Fn(&str) -> Flight = &send;
        let (palette, shortcuts, i18n, snapshot) = (
            &mut self.palette,
            &self.shortcuts,
            &self.i18n,
            &self.snapshot,
        );
        let mut output = self.ctx.run_ui(input, |ui| {
            let cx = ViewContext {
                server: None,
                i18n,
                tokens: &tokens,
                screen: &Screen::Home,
                preferences: &ClientSettings::default(),
            };
            palette.take_keys(ui.ctx());
            action = palette.draw(
                ui.ctx(),
                &cx,
                shortcuts,
                Some(("env", snapshot)),
                Some(send),
            );
        });
        output.textures_delta.clear();
        (action, output)
    }

    fn press(&mut self, key: Key) -> Option<Action> {
        self.frame(vec![Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }])
        .0
    }

    fn type_text(&mut self, text: &str) {
        self.frame(vec![Event::Text(text.to_owned())]);
    }

    fn position(&mut self, text: &str) -> Option<Pos2> {
        let (_, output) = self.frame(Vec::new());
        output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(shape) if shape.galley.text() == text => {
                    Some(shape.visual_bounding_rect().center())
                }
                _ => None,
            })
    }

    fn click(&mut self, pos: Pos2) -> Option<Action> {
        let mut action = None;
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            let button = Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            action = action.or(self.frame(vec![button]).0);
        }
        action
    }
}

#[test]
fn typing_searches_and_enter_opens_the_highlighted_row() {
    let mut window = Window::new();
    window.type_text("login");
    assert!(window.position("Fix the login form").is_some());
    assert!(window.position("Write docs").is_none());
    assert_eq!(window.press(Key::Enter), Some(thread_action("t1")));
}

#[test]
fn arrows_move_the_highlight_and_wrap() {
    let mut window = Window::new();
    window.press(Key::ArrowDown);
    window.press(Key::ArrowDown);
    assert_eq!(
        window.press(Key::Enter),
        Some(Action::Open(Screen::Settings(SettingsSection::Root)))
    );
    window.press(Key::ArrowUp);
    window.press(Key::ArrowUp);
    window.press(Key::ArrowUp);
    // Up from the first row reaches the last: the oldest recent thread.
    assert_eq!(window.press(Key::Enter), Some(thread_action("t1")));
}

#[test]
fn a_click_picks_a_row_and_escape_or_the_backdrop_closes() {
    let mut window = Window::new();
    let pos = window.position("Speed up startup").expect("row");
    assert_eq!(window.click(pos), Some(thread_action("t3")));
    assert_eq!(
        window.click(Pos2::new(5.0, 790.0)),
        Some(Action::TogglePalette)
    );
    assert_eq!(window.press(Key::Escape), Some(Action::TogglePalette));
}

#[test]
fn shows_message_matches_the_server_returns_and_its_failure() {
    let mut window = Window::new();
    window.type_text("token");
    window.frame(Vec::new());
    assert!(window.position("Searching thread messages…").is_some());
    assert!(
        window
            .server
            .answer(0, Ok(vec![hit("t3", "token refresh")]))
    );
    window.frame(Vec::new());
    assert!(window.position("token refresh").is_some());
    window.type_text("zz");
    window.frame(Vec::new());
    window.frame(Vec::new());
    window.server.answer(1, Err("boom".to_owned()));
    window.frame(Vec::new());
    assert!(
        window
            .position("Couldn't search thread messages. boom")
            .is_some()
    );
}

#[test]
fn says_when_nothing_matches() {
    let mut window = Window::new();
    window.type_text(">zzzz");
    assert!(window.position("No matching actions.").is_some());
}

#[test]
fn takes_the_keyboard_and_gives_it_back() {
    let mut window = Window::new();
    assert_eq!(
        window.ctx.memory(|memory| memory.focused()),
        Some(input_id())
    );
    window.palette.close(&window.ctx);
    let other = Id::unique("composer");
    window.ctx.memory_mut(|memory| memory.request_focus(other));
    window.palette.open(&window.ctx);
    assert_eq!(
        window.ctx.memory(|memory| memory.focused()),
        Some(input_id())
    );
    window.palette.close(&window.ctx);
    assert_eq!(window.ctx.memory(|memory| memory.focused()), Some(other));
}
