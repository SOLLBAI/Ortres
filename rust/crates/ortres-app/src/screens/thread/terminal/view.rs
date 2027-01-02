//! One terminal: its stream from the server, what is typed into it and how it is painted.
//! GPUI draws at most once a frame and never a view that is not on the window, so output is
//! only fed to the screen as it comes.

use std::collections::VecDeque;

use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::*;
use serde_json::{Value, json};
use vt100::MouseProtocolMode;

use super::grid::{self, Cells, Frame};
use super::screen::{At, Screen, Status};
use super::{keys, menu, path_link, strings};
use crate::data::TERMINAL_OPERATE;
use crate::live::commands::{holds, new_id, reason};
use crate::live::{self, Live};
use crate::screens::thread::panel::browser::open_terminal_link;
use crate::screens::thread::panel::details::open_favorite;
use crate::shell::shortcuts::{self, ModifierState, ShortcutContext};
use crate::theme::Theme;

/// The key context in which `Tab` is the shell's, not the window's.
const CONTEXT: &str = "Terminal";
const PADDING: f32 = 8.;
/// The most that one `terminal.write` takes.
const WRITE_LIMIT: usize = 65_536;

/// Where and how the server starts the shell.
#[derive(Clone, Debug, PartialEq)]
pub struct Launch {
    pub thread_id: String,
    pub terminal_id: String,
    pub cwd: String,
    pub worktree_path: Option<String>,
    pub env: Value,
}

/// A shortcut of the terminal, for the tabs around it.
pub struct TerminalCommand(pub &'static str);

/// Selected output for the message box, as a context record.
pub struct Quoted(pub Value);

/// What a relayed terminal has for the program behind it.
pub enum Typed {
    Data(String),
    Size { rows: u16, cols: u16 },
}

/// One `terminal.write` in the queue; chunks of a long bracketed paste share `group`.
#[derive(Clone, Debug)]
struct QueuedWrite {
    data: String,
    group: u64,
    paste: bool,
    close_marker: bool,
}

#[derive(Default)]
struct WriteQueue {
    items: VecDeque<QueuedWrite>,
    next_group: u64,
    writing: bool,
}

impl WriteQueue {
    fn push(&mut self, data: &str) {
        if data.is_empty() {
            return;
        }
        let chunks = chunk_write(data, WRITE_LIMIT);
        let group = self.next_group;
        self.next_group += 1;
        let paste =
            chunks.len() > 1 && data.starts_with("\x1b[200~") && data.ends_with("\x1b[201~");
        for data in chunks {
            self.items.push_back(QueuedWrite {
                data,
                group,
                paste,
                close_marker: false,
            });
        }
    }

    fn start(&mut self) -> Option<QueuedWrite> {
        if self.writing {
            return None;
        }
        let item = self.items.pop_front()?;
        self.writing = true;
        Some(item)
    }

    /// Clears `writing`; a failed bracketed paste leaves its end marker before later input.
    fn finish(&mut self, item: &QueuedWrite, failed: bool) {
        self.writing = false;
        if !failed {
            return;
        }
        if item.close_marker {
            self.items.clear();
        } else if item.paste {
            let group = item.group;
            self.items.retain(|queued| queued.group != group);
            self.items.push_front(QueuedWrite {
                data: "\x1b[201~".to_owned(),
                group,
                paste: true,
                close_marker: true,
            });
        } else {
            self.items.clear();
        }
    }
}

fn chunk_write(data: &str, limit: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let mut end = rest.len().min(limit);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        chunks.push(rest[..end].to_owned());
        rest = &rest[end..];
    }
    chunks
}

pub struct TerminalView {
    launch: Launch,
    screen: Screen,
    focus: FocusHandle,
    /// Takes the keyboard at the next frame.
    wants_focus: bool,
    cells: Cells,
    /// The first and the last cell selected, and whether the mouse is still down.
    selection: Option<(At, At)>,
    dragging: bool,
    /// The selection stands for everything held, not only the cells on screen.
    all: bool,
    /// The button a program that asked for the mouse was told is down, and the cell it
    /// heard of last.
    pressed: Option<u8>,
    hovered: At,
    /// Typed and not yet sent: one write is under way at a time, so their order holds.
    writes: WriteQueue,
    scrolled: f32,
    stream: Option<Task<()>>,
    /// The stream ended; a change of the connection asks again.
    failed: bool,
    _live: Subscription,
    /// Its program is not a shell of a thread: what is typed leaves as [`Typed`].
    relayed: bool,
    /// How much of the relayed output is on the screen.
    shown: u64,
}

impl EventEmitter<TerminalCommand> for TerminalView {}
impl EventEmitter<Quoted> for TerminalView {}
impl EventEmitter<Typed> for TerminalView {}

/// Takes `Tab` from the window's focus order while a terminal has the keyboard.
fn bind_keys(cx: &mut App) {
    struct Bound;
    impl Global for Bound {}
    if !cx.has_global::<Bound>() {
        cx.set_global(Bound);
        cx.bind_keys(
            ["tab", "shift-tab"].map(|keys| KeyBinding::new(keys, NoAction {}, Some(CONTEXT))),
        );
    }
}

impl TerminalView {
    pub fn new(launch: Launch, takes_focus: bool, cx: &mut Context<Self>) -> Self {
        bind_keys(cx);
        let live = cx.observe_global::<Live>(|this, cx| {
            if this.failed {
                this.failed = false;
                cx.notify();
            }
        });
        Self {
            launch,
            screen: Screen::default(),
            focus: cx.focus_handle(),
            wants_focus: takes_focus,
            cells: Cells::default(),
            selection: None,
            dragging: false,
            all: false,
            pressed: None,
            hovered: (0, 0),
            writes: WriteQueue::default(),
            scrolled: 0.,
            stream: None,
            failed: false,
            _live: live,
            relayed: false,
            shown: 0,
        }
    }

    /// A screen for a program that someone else runs, such as a sign-in.
    pub fn relayed(cx: &mut Context<Self>) -> Self {
        let launch = Launch {
            thread_id: String::new(),
            terminal_id: String::new(),
            cwd: String::new(),
            worktree_path: None,
            env: Value::Null,
        };
        let mut view = Self::new(launch, true, cx);
        view.relayed = true;
        view
    }

    /// Takes in the output so far: `offset` counts all of it, `output` may hold only its end.
    pub fn show_output(&mut self, output: &str, offset: u64, cx: &mut Context<Self>) {
        if offset == self.shown {
            return;
        }
        let length = output.encode_utf16().count() as u64;
        let fresh = offset.checked_sub(self.shown).filter(|it| *it <= length);
        let skipped = match fresh {
            Some(fresh) => length - fresh,
            // Output was dropped or started over, so the screen starts over too.
            None => {
                self.screen.apply(&json!({ "type": "cleared" }));
                0
            }
        };
        let mut units = 0;
        let tail: String = output
            .chars()
            .skip_while(|it| {
                units += it.len_utf16() as u64;
                units <= skipped
            })
            .collect();
        self.shown = offset;
        if let Some(reply) = self
            .screen
            .apply(&json!({ "type": "output", "data": tail }))
        {
            self.write(reply, cx);
        }
        cx.notify();
    }

    /// A screen of recorded output, for pictures and tests. It asks no server.
    pub fn show_recorded(&mut self, output: &str, cx: &mut Context<Self>) {
        self.stream = Some(Task::ready(()));
        self.screen
            .apply(&json!({ "type": "output", "data": output }));
        cx.notify();
    }

    pub(super) fn has_selection(&self) -> bool {
        self.selection.is_some()
    }

    pub(super) fn is_relayed(&self) -> bool {
        self.relayed
    }

    /// Whether the right button that is down went to the program.
    fn program_has_right_button(&self) -> bool {
        self.pressed == Some(2)
    }

    pub(super) fn select_all(&mut self, cx: &mut Context<Self>) {
        let (rows, cols) = self.screen.size();
        let last = (rows.saturating_sub(1), cols.saturating_sub(1));
        self.selection = Some(((0, 0), last));
        self.all = true;
        cx.notify();
    }

    /// Hands the selected output to the message box.
    pub(super) fn quote(&mut self, cx: &mut Context<Self>) {
        let Some((start, end)) = self.selection.take() else {
            return;
        };
        cx.notify();
        let (text, first, last) = if self.all {
            let text = self.screen.all_text();
            let first = 1 + text.len() - text.trim_start_matches('\n').len();
            let text = text.trim_matches('\n').to_owned();
            let last = first + text.matches('\n').count();
            (text, first, last)
        } else {
            let above = self.screen.lines_above() + 1;
            let text = self.screen.text_between(start, end);
            let text = text.trim_matches('\n').to_owned();
            let first = above + usize::from(start.0.min(end.0));
            (text, first, above + usize::from(start.0.max(end.0)))
        };
        if text.is_empty() {
            return;
        }
        let terminal = super::screen::label(&self.launch.terminal_id);
        let label = if first == last {
            strings::QUOTED_LINE
        } else {
            strings::QUOTED_LINES
        };
        let label = label
            .replace("{terminal}", &terminal)
            .replace("{start}", &first.to_string())
            .replace("{end}", &last.to_string());
        cx.emit(Quoted(json!({
            "version": 1,
            "contextId": format!("terminal_{}", new_id()),
            "kind": "terminal",
            "label": label,
            "terminalId": self.launch.terminal_id,
            "terminalLabel": terminal,
            "lineStart": first,
            "lineEnd": last,
            "text": text,
        })));
    }

    pub(super) fn takes_input(&self) -> bool {
        !matches!(self.screen.status, Status::Exited | Status::Closed)
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
    }

    pub(super) fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        self.screen.scroll_to_end();
        self.selection = None;
        cx.notify();
    }

    /// Opens the file whose path is at `at` in the preferred editor. `false` where there is none.
    fn open_path(&mut self, at: At, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // A sign-in has no folder to name files from.
        if self.relayed {
            return false;
        }
        let Some(path) = path_link::path_at(&self.screen, at, &self.launch.cwd) else {
            return false;
        };
        open_favorite(&path, window, cx);
        true
    }

    pub fn take_focus(&mut self, cx: &mut Context<Self>) {
        self.wants_focus = true;
        cx.notify();
    }

    fn attach(&mut self, cx: &mut Context<Self>) {
        let connected = Live::get(cx).is_some_and(|live| live.data().is_some());
        if self.relayed
            || self.stream.is_some()
            || self.failed
            || !connected
            || !holds(cx, TERMINAL_OPERATE)
        {
            return;
        }
        let (rows, cols) = self.screen.size();
        let request = json!({
            "threadId": self.launch.thread_id,
            "terminalId": self.launch.terminal_id,
            "cwd": self.launch.cwd,
            "worktreePath": self.launch.worktree_path,
            "env": self.launch.env,
            "cols": cols,
            "rows": rows,
        });
        self.stream = Some(live::follow(
            cx,
            "terminal.attach",
            request,
            Self::take_event,
            |this, error, cx| {
                this.stream = None;
                this.failed = true;
                if let Some(error) = error {
                    let event = json!({ "type": "error", "message": reason(&error) });
                    this.screen.apply(&event);
                }
                cx.notify();
            },
        ));
    }

    /// Takes in one event of `terminal.attach`.
    pub(super) fn take_event(&mut self, event: Value, cx: &mut Context<Self>) {
        // The web app closes a terminal whose process ended, also one that had ended before.
        let ended = match event["type"].as_str() {
            Some("exited") => true,
            Some("snapshot") => event["snapshot"]["status"] == "exited",
            _ => false,
        };
        if let Some(reply) = self.screen.apply(&event) {
            self.write(reply, cx);
        }
        if ended {
            cx.emit(TerminalCommand("terminal.exited"));
        }
        cx.notify();
    }

    /// Sends bytes to the shell, after what is already on its way.
    fn write(&mut self, data: String, cx: &mut Context<Self>) {
        if self.relayed {
            if !data.is_empty() {
                cx.emit(Typed::Data(data));
            }
            return;
        }
        if !holds(cx, TERMINAL_OPERATE) {
            self.writes.items.clear();
            return;
        }
        self.writes.push(&data);
        if let Some(item) = self.writes.start() {
            self.send_write(item, cx);
        }
    }

    fn send_write(&mut self, item: QueuedWrite, cx: &mut Context<Self>) {
        let request = json!({
            "threadId": self.launch.thread_id,
            "terminalId": self.launch.terminal_id,
            "data": item.data,
        });
        live::call(
            cx,
            "terminal.write",
            request,
            move |this: &mut Self, answer, cx| {
                let failed = answer.is_err();
                if let Err(error) = answer {
                    let message = format!("{}: {}", strings::WRITE_FAILED, reason(&error));
                    this.screen
                        .apply(&json!({ "type": "error", "message": message }));
                }
                this.writes.finish(&item, failed);
                if let Some(next) = this.writes.start() {
                    this.send_write(next, cx);
                }
                if failed {
                    cx.notify();
                }
            },
        );
    }

    /// What a person typed or pasted.
    pub(super) fn send(&mut self, data: String, cx: &mut Context<Self>) {
        if matches!(self.screen.status, Status::Exited | Status::Closed) {
            return;
        }
        self.screen.scroll_to_end();
        self.selection = None;
        self.write(data, cx);
        cx.notify();
    }

    fn resize(&mut self, rows: u16, cols: u16, cx: &mut Context<Self>) {
        if !self.screen.resize(rows, cols) {
            return;
        }
        self.selection = None;
        if self.relayed {
            return cx.emit(Typed::Size { rows, cols });
        }
        if self.stream.is_none() || !holds(cx, TERMINAL_OPERATE) {
            return;
        }
        let request = json!({
            "threadId": self.launch.thread_id,
            "terminalId": self.launch.terminal_id,
            "cols": cols,
            "rows": rows,
        });
        // A size the server did not take is sent again with the next one.
        live::call(cx, "terminal.resize", request, |_: &mut Self, _, _| {});
    }

    /// Fits the screen to the space and shapes it.
    fn prepare(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Frame {
        let theme = Theme::installed(cx).clone();
        let font_size = theme.typography.terminal_size;
        let text = window.text_system();
        let id = text.resolve_font(&font(theme.typography.terminal_font_family.clone()));
        let width = text.ch_advance(id, font_size).unwrap_or(font_size * 0.6);
        let height = (font_size * 1.35).round();
        let inner = bounds.size - size(px(2. * PADDING), px(2. * PADDING));
        // The casts saturate; a space too small for one cell keeps the smallest screen.
        let cols = ((f32::from(inner.width) / f32::from(width)) as u16).clamp(2, 1000);
        let rows = ((f32::from(inner.height) / f32::from(height)) as u16).clamp(1, 500);
        self.cells = Cells {
            origin: bounds.origin + point(px(PADDING), px(PADDING)),
            width,
            height,
        };
        self.resize(rows, cols, cx);
        let focused = self.focus.is_focused(window);
        grid::frame(
            &self.screen,
            self.cells,
            self.selection,
            focused,
            &theme,
            window,
        )
    }

    fn cell_at(&self, position: Point<Pixels>) -> At {
        let (rows, cols) = self.screen.size();
        self.cells.at(position, rows, cols)
    }

    pub(super) fn copy(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((start, end)) = self.selection.take() else {
            return false;
        };
        let text = if self.all {
            self.screen.all_text().trim_matches('\n').to_owned()
        } else {
            self.screen.text_between(start, end)
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        cx.notify();
        true
    }

    pub(super) fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.screen.vt().bracketed_paste() {
            // The text cannot close the bracket around itself.
            let text = text.replace('\x1b', "");
            self.send(format!("\x1b[200~{text}\x1b[201~"), cx);
        } else {
            self.send(text, cx);
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let held = key.modifiers;
        let modifiers = ModifierState {
            control: held.control,
            alt: held.alt,
            shift: held.shift,
            platform: held.platform,
        };
        let context = ShortcutContext {
            terminal_focus: true,
            ..ShortcutContext::default()
        };
        let keymap = shortcuts::keymap(cx);
        let is_mac = cfg!(target_os = "macos");
        let command = keymap.command_for(&key.key, modifiers, context, is_mac);
        let own = [
            "terminal.new",
            "terminal.close",
            "terminal.split",
            "terminal.splitVertical",
        ];
        if let Some(command) = command {
            if let Some(command) = own.into_iter().find(|own| *own == command) {
                cx.stop_propagation();
                cx.emit(TerminalCommand(command));
            }
            // Every other shortcut of the app goes on to it.
            return;
        }
        let secondary = if is_mac { held.platform } else { held.control };
        let copies = key.key == "c" && secondary;
        if copies && self.copy(cx) {
            cx.stop_propagation();
            return;
        }
        let pastes = (key.key == "v" && secondary) || (key.key == "insert" && held.shift);
        if pastes {
            cx.stop_propagation();
            self.paste(cx);
            return;
        }
        if held.shift && matches!(key.key.as_str(), "pageup" | "pagedown") {
            let (rows, _) = self.screen.size();
            let page = i32::from(rows.saturating_sub(1).max(1));
            self.screen
                .scroll(if key.key == "pageup" { page } else { -page });
            self.selection = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if let Some(bytes) = keys::bytes(key, self.screen.vt().application_cursor(), is_mac) {
            window.prevent_default();
            cx.stop_propagation();
            self.send(bytes, cx);
        }
    }

    fn on_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let height = self.cells.height;
        if height <= px(0.) {
            return;
        }
        self.scrolled += f32::from(event.delta.pixel_delta(height).y) / f32::from(height);
        let lines = self.scrolled.trunc();
        self.scrolled -= lines;
        // The cast saturates; a wheel cannot turn that far.
        let lines = lines as i32;
        if lines == 0 {
            return;
        }
        cx.stop_propagation();
        if self.reports_mouse(event.modifiers) {
            let at = self.cell_at(event.position);
            let button = if lines > 0 { 64 } else { 65 };
            for _ in 0..lines.unsigned_abs().min(20) {
                self.report(button, at, false, event.modifiers, cx);
            }
            return;
        }
        if self.screen.vt().alternate_screen() {
            // A full-screen program keeps no history: the wheel moves in it.
            let key = if lines > 0 { "up" } else { "down" };
            let Ok(key) = Keystroke::parse(key) else {
                return;
            };
            let application = self.screen.vt().application_cursor();
            if let Some(bytes) = keys::bytes(&key, application, false) {
                self.write(bytes.repeat(lines.unsigned_abs().min(20) as usize), cx);
            }
            return;
        }
        self.screen.scroll(lines);
        self.selection = None;
        cx.notify();
    }

    /// Whether the mouse is the program's. Shift keeps it for selecting text.
    fn reports_mouse(&self, held: Modifiers) -> bool {
        self.screen.status == Status::Running
            && self.screen.vt().mouse_protocol_mode() != MouseProtocolMode::None
            && !held.shift
    }

    fn report(
        &mut self,
        button: u8,
        at: At,
        released: bool,
        held: Modifiers,
        cx: &mut Context<Self>,
    ) {
        let keys = 8 * u8::from(held.alt) + 16 * u8::from(held.control);
        let encoding = self.screen.vt().mouse_protocol_encoding();
        self.hovered = at;
        if let Some(report) = keys::mouse(button + keys, at, released, encoding) {
            self.write(report, cx);
        }
    }

    /// Tells the program of a press; false when the mouse is not its own.
    fn press(&mut self, event: &MouseDownEvent, button: u8, cx: &mut Context<Self>) -> bool {
        if !self.reports_mouse(event.modifiers) {
            return false;
        }
        self.screen.scroll_to_end();
        self.selection = None;
        self.pressed = Some(button);
        let at = self.cell_at(event.position);
        self.report(button, at, false, event.modifiers, cx);
        cx.notify();
        true
    }

    fn on_other_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        let button = if event.button == MouseButton::Middle {
            1
        } else {
            2
        };
        self.press(event, button, cx);
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        let at = self.cell_at(event.position);
        if event.modifiers.secondary(cx) && self.open_path(at, window, cx) {
            return;
        }
        if event.modifiers.secondary(cx)
            && let Some(link) = self.screen.link_at(at)
        {
            open_terminal_link(&link, &self.launch.thread_id, cx);
            return;
        }
        if self.press(event, 0, cx) {
            return;
        }
        self.selection = Some((at, at));
        self.all = false;
        self.dragging = true;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mode = self.screen.vt().mouse_protocol_mode();
        let follows = match mode {
            MouseProtocolMode::AnyMotion => true,
            MouseProtocolMode::ButtonMotion => self.pressed.is_some(),
            _ => false,
        };
        if follows && !self.dragging && self.reports_mouse(event.modifiers) {
            let at = self.cell_at(event.position);
            if at != self.hovered {
                let button = 32 + self.pressed.unwrap_or(3);
                self.report(button, at, false, event.modifiers, cx);
            }
            return;
        }
        if !self.dragging || event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let at = self.cell_at(event.position);
        if let Some((_, end)) = &mut self.selection
            && *end != at
        {
            *end = at;
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(button) = self.pressed.take() {
            // The oldest mode hears of presses only.
            if self.screen.vt().mouse_protocol_mode() != MouseProtocolMode::Press {
                let at = self.cell_at(event.position);
                self.report(button, at, true, event.modifiers, cx);
            }
            return;
        }
        self.dragging = false;
        // A click selects nothing.
        if self.selection.is_some_and(|(start, end)| start == end) {
            self.selection = None;
        }
        cx.notify();
    }
}

/// Typed text and input methods.
impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !text.is_empty() {
            self.send(text.to_owned(), cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        _: &str,
        _: Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        // Text that an input method is still composing is not the shell's yet.
    }

    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // Where an input method puts its list of choices.
        let (row, col) = self.screen.vt().cursor_position();
        let origin = point(
            self.cells.origin.x + self.cells.width * f32::from(col),
            self.cells.origin.y + self.cells.height * f32::from(row),
        );
        Some(Bounds::new(
            origin,
            size(self.cells.width, self.cells.height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let (view, painted, focus) = (cx.entity(), cx.entity(), self.focus.clone());
        let surface = canvas(
            move |bounds, window, cx| {
                view.update(cx, |this, cx| {
                    let frame = this.prepare(bounds, window, cx);
                    // The first frame tells the size that the shell starts with.
                    cx.defer_in(window, |this, window, cx| {
                        this.attach(cx);
                        if std::mem::take(&mut this.wants_focus) {
                            window.focus(&this.focus, cx);
                        }
                    });
                    frame
                })
            },
            move |bounds, frame: Frame, window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, painted), cx);
                frame.paint(window, cx);
            },
        )
        .size_full();
        div()
            .id(SharedString::from(format!(
                "terminal-{}",
                self.launch.terminal_id
            )))
            .role(Role::Terminal)
            .aria_label(super::screen::label(&self.launch.terminal_id))
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .tab_index(0)
            .size_full()
            .overflow_hidden()
            .cursor_text()
            .bg(theme.colors.terminal_background)
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll(cx.listener(Self::on_wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_other_down))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_other_down))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .child(surface)
            .context_menu({
                let view = cx.entity();
                move |popup, _, cx| {
                    // An empty menu is not shown.
                    if view.read(cx).program_has_right_button() {
                        popup
                    } else {
                        menu::items(popup, &view, cx)
                    }
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui_kit::TestAppContext;

    use super::*;
    use crate::theme::apply_to_gpui_kit;

    #[gpui_kit::test]
    fn a_program_that_asked_for_the_mouse_hears_of_a_click(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_to_gpui_kit(&Theme::light(), cx);
        });
        let window = cx.add_window(|_, cx| TerminalView::relayed(cx));
        let sent = Rc::new(RefCell::new(String::new()));
        let heard = sent.clone();
        cx.update(|cx| {
            let view = window.entity(cx).unwrap();
            cx.subscribe(&view, move |_, typed: &Typed, _| {
                if let Typed::Data(data) = typed {
                    heard.borrow_mut().push_str(data);
                }
            })
            .detach();
        });
        window
            .update(cx, |view, window, cx| {
                view.show_output("\x1b[?1000h\x1b[?1006h", 16, cx);
                let down = MouseDownEvent {
                    button: MouseButton::Left,
                    ..MouseDownEvent::default()
                };
                view.on_mouse_down(&down, window, cx);
                let up = MouseUpEvent {
                    button: MouseButton::Left,
                    ..MouseUpEvent::default()
                };
                view.on_mouse_up(&up, window, cx);
                assert_eq!(view.selection, None);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(*sent.borrow(), "\x1b[<0;1;1M\x1b[<0;1;1m");
    }

    #[test]
    fn a_failed_second_write_of_a_long_paste_sends_the_end_marker_next() {
        let paste = format!("\x1b[200~{}~\x1b[201~", "a".repeat(WRITE_LIMIT));
        let mut queue = WriteQueue::default();
        queue.push(&paste);
        let first = queue.start().expect("first write");
        assert!(first.data.starts_with("\x1b[200~"));
        queue.finish(&first, false);
        let second = queue.start().expect("second write");
        assert!(second.paste);
        queue.finish(&second, true);
        let marker = queue.start().expect("end marker");
        assert_eq!(marker.data, "\x1b[201~");
        queue.finish(&marker, false);
        assert!(queue.start().is_none());
    }

    #[test]
    fn text_typed_during_a_failed_paste_reaches_the_shell_after_the_end_marker() {
        let paste = format!("\x1b[200~{}~\x1b[201~", "a".repeat(WRITE_LIMIT));
        let mut queue = WriteQueue::default();
        queue.push(&paste);
        let first = queue.start().expect("first write");
        queue.finish(&first, false);
        let second = queue.start().expect("second write");
        queue.push("typed");
        queue.finish(&second, true);
        let marker = queue.start().expect("end marker");
        assert_eq!(marker.data, "\x1b[201~");
        queue.finish(&marker, false);
        let typed = queue.start().expect("typed keys");
        assert_eq!(typed.data, "typed");
        queue.finish(&typed, false);
        assert!(queue.start().is_none());
    }
}
