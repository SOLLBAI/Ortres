use std::time::Duration;

use eframe::egui::{
    self, Event, PointerButton, Pos2, RawInput, Rect, Shape, Vec2, ViewportId, vec2,
};
use ortres_client::store::Row;
use serde_json::{Value, json};

use super::patch::Document;
use super::patch::tests::{edit, section};
use super::turns::tests::{checkpoint, rows};
use super::*;
use crate::unported::Screen;
use crate::window_shell::{Theme, tokens};

const WINDOW: Vec2 = vec2(700.0, 500.0);

struct Window {
    ctx: egui::Context,
    panel: Panel,
    state: ThreadState,
    preferences: ClientSettings,
    wait: Wait<'static>,
    asked: Asked,
    wanted: Option<Target>,
    repaint: Duration,
    /// What a field beside the view holds, when there is one.
    field: Option<String>,
}

fn state_of(checkpoints: Vec<Value>) -> ThreadState {
    let empty = Rows::default;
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
            checkpoints: rows(checkpoints),
            context_handoffs: empty(),
            context_transfers: empty(),
            visible_turn_items: Arc::default(),
            updated_at: "".into(),
        }),
        status: ThreadStatus::Live,
        ..Default::default()
    }
}

fn window(selection: Selection) -> Window {
    let mut preferences = ClientSettings::default();
    preferences.set(FILES_COLLAPSED.key, false.into()).unwrap();
    Window {
        ctx: egui::Context::default(),
        panel: Panel {
            selection,
            ..Panel::default()
        },
        state: state_of(vec![checkpoint("a", 1), checkpoint("b", 2)]),
        preferences,
        wait: Wait::Loading,
        asked: Asked::default(),
        wanted: None,
        repaint: Duration::MAX,
        field: None,
    }
}

type Shown = Vec<(String, Rect)>;

fn texts(shape: &Shape, clip: Rect, out: &mut Shown) {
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

fn has(shown: &Shown, text: &str) -> bool {
    shown.iter().any(|(shown, _)| shown == text)
}

fn place(shown: &Shown, text: &str) -> Rect {
    let found = shown.iter().find(|(shown, _)| shown == text);
    let all: Vec<_> = shown.iter().map(|(text, _)| text).collect();
    found
        .unwrap_or_else(|| panic!("{text:?} is not in {all:?}"))
        .1
}

impl Window {
    fn frame(&mut self, events: Vec<Event>) -> Shown {
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, WINDOW)),
            ..Default::default()
        };
        let i18n = I18n::default();
        let mut asked = Asked::default();
        let mut wanted = None;
        let mut output = self.ctx.run_ui(input, |ui| {
            let cx = ViewContext {
                server: None,
                i18n: &i18n,
                tokens: &tokens(Theme::Dark),
                screen: &Screen::Home,
                preferences: &self.preferences,
            };
            if let Some(field) = &mut self.field {
                ui.text_edit_singleline(field);
            }
            wanted = self.panel.follow(&self.state, cx.preferences);
            let pass = self.panel.show(ui, &cx, &self.state, self.wait);
            asked.close |= pass.close;
            asked.retry |= pass.retry;
        });
        self.asked = asked;
        self.wanted = wanted;
        self.repaint = output.viewport_output[&ViewportId::ROOT].repaint_delay;
        output.textures_delta.clear();
        let mut shown = Vec::new();
        for clipped in &output.shapes {
            texts(&clipped.shape, clipped.clip_rect, &mut shown);
        }
        assert!(
            !shown.iter().any(|(text, _)| text.contains("First use of")),
            "two widgets share an id: {shown:?}"
        );
        shown
    }

    fn settle(&mut self) -> Shown {
        for _ in 0..4 {
            self.frame(Vec::new());
        }
        self.frame(Vec::new())
    }

    fn receive(&mut self, patch: &str) {
        self.settle();
        let target = self.wanted.clone().expect("a diff to ask for");
        let document = Document::read(vec![section(patch)]);
        self.panel.receive(target, document);
    }

    fn click(&mut self, text: &str) -> Asked {
        let shown = self.settle();
        let pos = place(&shown, text).center();
        self.frame(vec![Event::PointerMoved(pos)]);
        let mut asked = Asked::default();
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
            asked.close |= self.asked.close;
            asked.retry |= self.asked.retry;
        }
        asked
    }

    fn press(&mut self, key: Key) -> Asked {
        self.frame(vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
        self.asked
    }
}

#[test]
fn files_fold_one_by_one_and_together() {
    let mut window = window(Selection::Thread);
    window.receive(&(edit("a.rs", "first") + &edit("b.rs", "second")));
    let shown = window.settle();
    assert!(has(&shown, "first") && has(&shown, "second"));
    assert!(has(&shown, "+2") && has(&shown, "−2"));
    window.click("a.rs");
    let shown = window.settle();
    assert!(!has(&shown, "first") && has(&shown, "second"));
    window.click("a.rs");
    assert!(has(&window.settle(), "first"));
    window.click("Collapse all files");
    let shown = window.settle();
    assert!(!has(&shown, "first") && !has(&shown, "second"));
    window.click("b.rs");
    assert!(has(&window.settle(), "second"));
    window.click("Collapse all files");
    window.click("Expand all files");
    let shown = window.settle();
    assert!(has(&shown, "first") && has(&shown, "second"));
    window.frame(Vec::new());
    assert_eq!(window.repaint, Duration::MAX, "it repaints at rest");
}

#[test]
fn files_start_folded_unless_the_reader_set_otherwise() {
    let mut window = window(Selection::Thread);
    window.preferences = ClientSettings::default();
    window.receive(&edit("a.rs", "first"));
    let shown = window.settle();
    assert!(has(&shown, "a.rs") && !has(&shown, "first"));
}

#[test]
fn a_hundred_thousand_lines_draw_only_what_is_on_screen() {
    let lines = 100_000;
    let body: String = (0..lines).map(|line| format!("+line {line}\n")).collect();
    let patch = format!(
        "diff --git a/big.rs b/big.rs\nnew file mode 100644\n--- /dev/null\n+++ b/big.rs\n\
         @@ -0,0 +1,{lines} @@\n{body}{}",
        edit("z.rs", "after")
    );
    let mut window = window(Selection::Thread);
    window.receive(&patch);
    let shown = window.settle();
    assert!(has(&shown, "line 0"));
    let most = 40;
    assert!(window.panel.viewer.drawn_lines <= most);
    window.press(Key::End);
    let shown = window.settle();
    assert!(has(&shown, "after"), "{shown:?}");
    assert!(window.panel.viewer.drawn_lines <= most);
    window.press(Key::PageUp);
    let shown = window.settle();
    assert!(window.panel.viewer.drawn_lines <= most);
    // The file's name stays in view far below its start, and folding it from there keeps it.
    let header = place(&shown, "big.rs");
    assert!(header.top() < 120.0, "{header:?}");
    window.click("big.rs");
    let shown = window.settle();
    assert!(has(&shown, "big.rs") && has(&shown, "after"));
    assert_eq!(window.panel.viewer.offset().y, 0.0);
}

#[test]
fn a_new_version_keeps_the_folds_and_the_place() {
    let mut window = window(Selection::Thread);
    let long = |name: &str| {
        let lines: String = (0..200).map(|line| format!("+{name} {line}\n")).collect();
        format!(
            "diff --git a/{name} b/{name}\nnew file mode 100644\n--- /dev/null\n+++ b/{name}\n\
             @@ -0,0 +1,200 @@\n{lines}"
        )
    };
    window.receive(&(long("b") + &long("c")));
    window.click("b");
    for _ in 0..3 {
        window.press(Key::PageDown);
    }
    let before = window.settle();
    let first = before
        .iter()
        .find(|(text, _)| text.starts_with("c "))
        .expect("a line of c");
    // The next turn finishes: the thread's diff is asked for again.
    let held = window.wanted.clone();
    window.state = state_of(vec![
        checkpoint("a", 1),
        checkpoint("b", 2),
        checkpoint("c", 3),
    ]);
    let waiting = window.settle();
    assert_ne!(window.wanted, held);
    assert!(has(&waiting, &first.0), "the older one stays meanwhile");
    window.receive(&(long("a") + &long("b") + &long("c")));
    let after = window.settle();
    let moved = place(&after, &first.0).top() - first.1.top();
    assert!(moved.abs() < 1.5, "it moved by {moved}");
    window.press(Key::Home);
    window.click("a");
    let shown = window.settle();
    assert!(has(&shown, "b") && !has(&shown, "b 0"));
}

#[test]
fn another_turn_starts_from_nothing() {
    let turn = |run: &str| Selection::Turn(run.to_owned());
    let mut window = window(turn("a"));
    window.receive(&edit("a.rs", "first"));
    assert!(has(&window.settle(), "Turn 1"));
    window.panel.selection = turn("b");
    let shown = window.settle();
    assert!(has(&shown, "Latest turn") && has(&shown, "Loading checkpoint diff..."));
    // Taken back: the latest one that is left shows instead.
    window.state = state_of(vec![checkpoint("a", 1)]);
    window.settle();
    assert_eq!(window.panel.selection, turn("a"));
    window.state = state_of(Vec::new());
    assert!(has(&window.settle(), "No completed turns yet."));
}

#[test]
fn the_list_of_turns_picks_one() {
    let mut window = window(Selection::Thread);
    window.receive(&edit("a.rs", "first"));
    window.click("Thread");
    let shown = window.settle();
    let turn = shown
        .iter()
        .find(|(text, _)| text.starts_with("Turn 1 · "))
        .expect("the first turn")
        .0
        .clone();
    // Escape closes the list and leaves the view.
    assert!(!window.press(Key::Escape).close);
    window.settle();
    window.click("Thread");
    window.click(&turn);
    window.settle();
    assert_eq!(window.panel.selection, Selection::Turn("a".to_owned()));
}

#[test]
fn says_why_there_is_nothing_to_show() {
    let mut window = window(Selection::Thread);
    assert!(has(&window.settle(), "Loading checkpoint diff..."));
    window.wait = Wait::Offline("Not connected");
    assert!(has(&window.settle(), "Not connected"));
    window.wait = Wait::Failed("Git broke.");
    let shown = window.settle();
    assert!(has(&shown, "Couldn't load this diff.") && has(&shown, "Git broke."));
    assert!(window.click("Retry").retry);
    window.wait = Wait::Loading;
    window.receive("");
    assert!(has(&window.settle(), "No net changes in this selection."));
    let mut missing = checkpoint("a", 1);
    missing["status"] = "missing".into();
    missing["files"] = json!([]);
    window.state = state_of(vec![missing]);
    assert!(has(
        &window.settle(),
        "Turn diffs are unavailable because this project is not a git repository."
    ));
    window.state.status = ThreadStatus::Deleted;
    assert!(has(&window.settle(), "This thread is no longer available."));
}

#[test]
fn files_without_lines_and_cut_diffs_say_so() {
    let mut window = window(Selection::Thread);
    window.receive(
        "diff --git a/a.png b/a.png\nindex 1..2 100644\nBinary files a/a.png and b/a.png differ\n\
         diff --git a/old.rs b/new.rs\nsimilarity index 100%\nrename from old.rs\nrename to new.rs\n\
         \n\n[truncated]",
    );
    let shown = window.settle();
    for text in [
        "The file is binary and cannot be displayed as text.",
        "No text diff for this file.",
        "old.rs → new.rs",
        "This preview exceeds the size limit. Changes shown are incomplete.",
    ] {
        assert!(has(&shown, text), "{text} in {shown:?}");
    }
    window.receive("not a patch\n  at all");
    let shown = window.settle();
    assert!(has(&shown, "Unsupported diff format. Showing raw patch."));
    assert!(has(&shown, "  at all"));
}

#[test]
fn a_very_long_line_is_cut() {
    let mut window = window(Selection::Thread);
    window.receive(&edit("a.js", &"x".repeat(1_000_000)));
    let shown = window.settle();
    let line = shown.iter().find(|(text, _)| text.starts_with("xxx"));
    let line = &line.expect("the line").0;
    assert!(line.ends_with("x …[995,000 more characters]"));
}

#[test]
fn escape_and_the_button_close() {
    let mut window = window(Selection::Thread);
    window.receive(&edit("a.rs", "first"));
    assert!(window.press(Key::Escape).close);
    assert!(!window.press(Key::Enter).close);
    assert!(window.click("Close").close);
}

#[test]
fn escape_leaves_a_field_before_it_closes() {
    let mut window = window(Selection::Thread);
    window.field = Some("name".to_owned());
    window.click("name");
    window.settle();
    assert!(!window.press(Key::Escape).close);
    window.settle();
    assert!(window.press(Key::Escape).close);
}

#[test]
fn whitespace_changes_come_back_on_request() {
    let mut window = window(Selection::Thread);
    window.receive(&edit("a.rs", "first"));
    assert!(window.wanted.as_ref().unwrap().ignore_whitespace);
    window.click("Hide whitespace changes");
    window.settle();
    assert!(!window.wanted.as_ref().unwrap().ignore_whitespace);
}
