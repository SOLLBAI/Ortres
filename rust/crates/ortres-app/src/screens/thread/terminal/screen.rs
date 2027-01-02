//! What one terminal shows: the server's events fed to [`vt100`], and what the view reads from it.

use std::num::NonZeroU16;

use serde_json::Value;

use super::strings;

/// The lines kept above the screen.
const SCROLLBACK: usize = 5_000;
const COLS: u16 = 80;
const ROWS: u16 = 24;

/// What a program asked of the terminal and waits for.
#[derive(Default)]
pub struct Replies(String);

impl vt100::Callbacks for Replies {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        first: Option<u8>,
        _: Option<u8>,
        params: &[&[u16]],
        last: char,
    ) {
        let param = params.first().and_then(|param| param.first()).copied();
        if first.is_some() {
            return;
        }
        match (last, param.unwrap_or(0)) {
            // Windows' own console asks where the cursor is and waits for the answer.
            ('n', 6) => {
                let (row, col) = screen.cursor_position();
                self.0.push_str(&format!("\x1b[{};{}R", row + 1, col + 1));
            }
            ('n', 5) => self.0.push_str("\x1b[0n"),
            ('c', 0) => self.0.push_str("\x1b[?1;2c"),
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// Nothing has come from the server yet.
    #[default]
    Connecting,
    Running,
    Exited,
    Closed,
}

/// A cell of the screen, by row and column.
pub type At = (u16, u16);

pub struct Screen {
    parser: vt100::Parser<Replies>,
    size: (u16, u16),
    pub status: Status,
}

fn parser(rows: u16, cols: u16) -> vt100::Parser<Replies> {
    let at_least = |value| NonZeroU16::new(value).unwrap_or(NonZeroU16::MIN);
    vt100::Parser::new_with_callbacks(
        at_least(rows),
        at_least(cols),
        SCROLLBACK,
        Replies::default(),
    )
}

impl Default for Screen {
    fn default() -> Self {
        Self {
            parser: parser(ROWS, COLS),
            size: (ROWS, COLS),
            status: Status::Connecting,
        }
    }
}

impl Screen {
    pub fn vt(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    /// `(rows, columns)`
    pub fn size(&self) -> (u16, u16) {
        self.size
    }

    /// Whether the size is another one now.
    pub fn resize(&mut self, rows: u16, cols: u16) -> bool {
        if (rows, cols) == self.size {
            return false;
        }
        if let (Some(rows_of), Some(cols_of)) = (NonZeroU16::new(rows), NonZeroU16::new(cols)) {
            self.parser.screen_mut().set_size(rows_of, cols_of);
            self.size = (rows, cols);
            return true;
        }
        false
    }

    fn say(&mut self, message: &str) {
        let line = strings::MESSAGE.replace("{message}", message);
        self.parser.process(format!("\r\n{line}\r\n").as_bytes());
    }

    fn restart(&mut self, snapshot: &Value) {
        let (rows, cols) = self.size;
        self.parser = parser(rows, cols);
        let history = snapshot["history"].as_str().unwrap_or_default();
        self.parser.process(history.as_bytes());
        // What the history asked for was answered when it was written.
        self.parser.callbacks_mut().0.clear();
        self.status = match snapshot["status"].as_str() {
            Some("exited" | "error") => Status::Exited,
            _ => Status::Running,
        };
        if let Some(error) = snapshot["error"].as_str() {
            self.say(error);
        }
    }

    /// Takes in one event of `terminal.attach`; what has to be written back to the shell.
    pub fn apply(&mut self, event: &Value) -> Option<String> {
        match event["type"].as_str().unwrap_or_default() {
            "snapshot" | "restarted" => self.restart(&event["snapshot"]),
            "output" => {
                let data = event["data"].as_str().unwrap_or_default();
                self.parser.process(data.as_bytes());
                if self.status != Status::Exited {
                    self.status = Status::Running;
                }
            }
            "cleared" => {
                let (rows, cols) = self.size;
                self.parser = parser(rows, cols);
            }
            "exited" if self.status != Status::Exited => {
                self.status = Status::Exited;
                self.say(strings::PROCESS_EXITED);
            }
            "closed" if self.status != Status::Closed => {
                self.status = Status::Closed;
                self.say(strings::TERMINAL_CLOSED);
            }
            "error" => self.say(event["message"].as_str().unwrap_or_default()),
            _ => {}
        }
        let replies = std::mem::take(&mut self.parser.callbacks_mut().0);
        (!replies.is_empty()).then_some(replies)
    }

    /// Lines up (positive) or down into what has scrolled away.
    pub fn scroll(&mut self, lines: i32) {
        let now = self.vt().scrollback();
        let next = now.saturating_add_signed(lines as isize);
        self.parser.screen_mut().set_scrollback(next);
    }

    pub fn scroll_to_end(&mut self) {
        self.parser.screen_mut().set_scrollback(0);
    }

    /// How many lines are held above the first one on screen.
    pub fn lines_above(&mut self) -> usize {
        let at = self.vt().scrollback();
        self.parser.screen_mut().set_scrollback(usize::MAX);
        let held = self.vt().scrollback();
        self.parser.screen_mut().set_scrollback(at);
        held.saturating_sub(at)
    }

    /// Everything that is held, also what is scrolled out of view.
    pub fn all_text(&mut self) -> String {
        let (rows, cols) = self.size;
        let at = self.vt().scrollback();
        self.parser.screen_mut().set_scrollback(usize::MAX);
        let held = self.vt().scrollback();
        let mut text = String::new();
        let mut read = 0;
        while read < held + usize::from(rows) {
            let offset = held.saturating_sub(read);
            self.parser.screen_mut().set_scrollback(offset);
            let vt = self.vt();
            let seen = read.saturating_sub(held - offset);
            for (row, line) in (0..rows).zip(vt.rows(0, cols)).skip(seen) {
                text.push_str(&line);
                if !vt.row_wrapped(row) {
                    text.push('\n');
                }
                read += 1;
            }
        }
        self.parser.screen_mut().set_scrollback(at);
        text
    }

    /// The text from one cell to another, both included, in either order.
    pub fn text_between(&self, one: At, other: At) -> String {
        let (start, end) = (one.min(other), one.max(other));
        self.vt()
            .contents_between(start.0, start.1, end.0, end.1.saturating_add(1))
    }

    /// The web address around `at`, also one that runs on over the next lines.
    pub fn link_at(&self, at: At) -> Option<String> {
        let (rows, cols) = self.size;
        let (mut first, mut last) = (at.0, at.0);
        while first > 0 && self.vt().row_wrapped(first - 1) {
            first -= 1;
        }
        while last + 1 < rows && self.vt().row_wrapped(last) {
            last += 1;
        }
        let mut text = Vec::new();
        for row in first..=last {
            for col in 0..cols {
                let cell = self.vt().cell(row, col)?;
                if cell.is_wide_continuation() {
                    text.push('\0');
                    continue;
                }
                text.push(cell.contents().chars().next().unwrap_or(' '));
            }
        }
        let clicked = usize::from(at.0 - first) * usize::from(cols) + usize::from(at.1);
        let link = link_around(&text, clicked)?;
        Some(link.replace('\0', ""))
    }
}

fn ends_link(c: char) -> bool {
    c.is_whitespace()
        || "\"'<>`|".contains(c)
        || matches!(
            c,
            '\u{2018}'..='\u{201F}'
                | '\u{2026}'
                | '\u{3000}'..='\u{303F}'
                | '\u{FF01}'..='\u{FF0F}'
                | '\u{FF1A}'..='\u{FF20}'
                | '\u{FF3B}'..='\u{FF40}'
                | '\u{FF5B}'..='\u{FF65}'
        )
}

fn link_around(line: &[char], at: usize) -> Option<String> {
    let ends = ends_link;
    if line.get(at).is_none_or(|c| ends(*c)) {
        return None;
    }
    let start = line[..at]
        .iter()
        .rposition(|c| ends(*c))
        .map_or(0, |i| i + 1);
    let end = line[at..]
        .iter()
        .position(|c| ends(*c))
        .map_or(line.len(), |i| at + i);
    let word: String = line[start..end].iter().collect();
    let from = word.find("https://").or_else(|| word.find("http://"))?;
    let mut link = word[from..].to_owned();
    while link.chars().last().is_some_and(ends) {
        link.pop();
    }

    // Markdown emphasis that wraps the address belongs to the prose, not the URL.
    let prefix = &word[..from];
    let mut budgets = [
        (
            '*',
            prefix.chars().rev().take_while(|c| *c == '*').count(),
        ),
        (
            '_',
            prefix.chars().rev().take_while(|c| *c == '_').count(),
        ),
    ];
    while let Some(last) = link.chars().last() {
        let Some((_, budget)) = budgets.iter_mut().find(|(mark, _)| *mark == last) else {
            break;
        };
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        link.pop();
    }

    while link
        .chars()
        .last()
        .is_some_and(|c| matches!(c, '.' | ',' | ';' | ':'))
    {
        link.pop();
    }
    // Closing brackets end the link only while they have no opener inside it.
    for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
        let mut excess = link.chars().filter(|c| *c == close).count() as isize
            - link.chars().filter(|c| *c == open).count() as isize;
        while excess > 0 && link.ends_with(close) {
            link.pop();
            excess -= 1;
        }
    }
    Some(link)
}

/// `getTerminalLabel`
pub fn label(terminal_id: &str) -> String {
    match number(terminal_id) {
        Some(number) => strings::TERMINAL_LABEL.replace("{number}", number),
        None => terminal_id.to_owned(),
    }
}

fn number(terminal_id: &str) -> Option<&str> {
    let rest = terminal_id
        .strip_prefix("terminal-")
        .or_else(|| terminal_id.strip_prefix("term-"))?;
    let digits = rest.split('-').next()?;
    (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())).then_some(digits)
}

/// `nextTerminalId`
pub fn next_id<'a>(taken: impl Iterator<Item = &'a str>) -> String {
    let used: Vec<&str> = taken.filter_map(number).collect();
    let mut next = 1_u32;
    while used.contains(&next.to_string().as_str()) {
        next += 1;
    }
    format!("term-{next}")
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    fn output(data: &str) -> Value {
        json!({ "type": "output", "threadId": "thread-1", "terminalId": "term-1", "data": data })
    }

    #[test]
    fn answers_where_the_cursor_is_but_not_for_the_history() {
        let mut screen = Screen::default();
        let history = json!({
            "type": "snapshot",
            "snapshot": { "history": "ready\x1b[6n", "status": "running" },
        });
        assert_eq!(screen.apply(&history), None);
        assert_eq!(
            screen.apply(&output("\x1b[6n")).as_deref(),
            Some("\x1b[1;6R")
        );
    }

    #[test]
    fn keeps_colours_and_says_that_the_process_ended() {
        let mut screen = Screen::default();
        screen.apply(&output("\x1b[31mred\x1b[0m"));
        let cell = screen.vt().cell(0, 0).unwrap();
        assert_eq!(cell.fgcolor(), vt100::Color::Idx(1));
        screen.apply(&json!({ "type": "exited" }));
        assert_eq!(screen.status, Status::Exited);
        assert!(screen.vt().contents().contains("[terminal] Process exited"));
    }

    #[test]
    fn finds_the_link_and_the_text_under_the_mouse() {
        let mut screen = Screen::default();
        screen.apply(&output("see (http://localhost:5173/a).\r\nnext"));
        assert_eq!(
            screen.link_at((0, 10)).as_deref(),
            Some("http://localhost:5173/a")
        );
        assert_eq!(screen.link_at((0, 1)), None);
        assert_eq!(screen.text_between((1, 3), (1, 0)), "next");
    }

    #[test]
    fn a_link_that_runs_over_two_lines_is_whole() {
        let mut screen = Screen::default();
        screen.resize(5, 20);
        screen.apply(&output("see https://example.com/authorize?id=42 now"));
        for at in [(0, 8), (1, 2)] {
            assert_eq!(
                screen.link_at(at).as_deref(),
                Some("https://example.com/authorize?id=42"),
                "{at:?}"
            );
        }
    }

    #[test]
    fn a_web_link_keeps_balanced_brackets_and_drops_punctuation_and_emphasis() {
        let cases = [
            (
                "see https://en.wikipedia.org/wiki/Foo_(bar) now",
                "https://en.wikipedia.org/wiki/Foo_(bar)",
            ),
            (
                "see https://example.com/path。next",
                "https://example.com/path",
            ),
            (
                "see https://example.com/path）next",
                "https://example.com/path",
            ),
            (
                "see **https://example.com/path** now",
                "https://example.com/path",
            ),
            (
                "see _https://example.com/path_ now",
                "https://example.com/path",
            ),
            (
                "see *https://example.com/path* now",
                "https://example.com/path",
            ),
            (
                "see “https://example.com/path” now",
                "https://example.com/path",
            ),
            (
                "see https://example.com/path… now",
                "https://example.com/path",
            ),
            (
                "see https://example.com/a(b)c) now",
                "https://example.com/a(b)c",
            ),
        ];
        for (line, expected) in cases {
            let chars: Vec<char> = line.chars().collect();
            let at = line[..line.find("https").unwrap()].chars().count() + 4;
            assert_eq!(
                link_around(&chars, at).as_deref(),
                Some(expected),
                "{line}"
            );
        }
    }

    #[test]
    fn names_and_numbers_terminals_like_the_web() {
        assert_eq!(label("term-2"), "Terminal 2");
        assert_eq!(label("dev"), "dev");
        assert_eq!(next_id(["term-1", "term-3", "dev"].into_iter()), "term-2");
    }
}
