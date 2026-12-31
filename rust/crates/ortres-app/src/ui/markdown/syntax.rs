//! Syntax colours of code, as the web has them: `pierre-dark` in the dark looks and its
//! darkened `pierre-light` (`apps/web/src/lib/readableSyntaxTheme.ts`) in the light one.
//!
//! The kit asks for colours while it draws, so this answers from a cache and hands what it does
//! not have to one background task, which loads syntect's languages when there is code to colour
//! and lets them go again when no more comes.
//! When the worker is done the views are drawn again. Code that is asked for while it grows
//! keeps the colours of its start meanwhile.

use std::collections::HashMap;
use std::ops::Range;
use std::pin::pin;
use std::str::FromStr as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;

use gpui_kit::{App, BackgroundExecutor, FontStyle, Global, HighlightStyle, Task};
use syntect::highlighting::{
    Color, FontStyle as SyntectFont, HighlightIterator, HighlightState, Highlighter,
    ScopeSelectors, StyleModifier, Theme, ThemeItem, ThemeSettings,
};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::theme::terminal;

/// Longer code stays plain.
const LONGEST_CODE: usize = 100_000;
/// Longer lines are not parsed, as the web's `tokenizeMaxLineLength` keeps them plain.
const LONGEST_LINE: usize = 1_000;
/// What the cache holds before it starts over.
const MOST_ENTRIES: usize = 2_000;
const MOST_BYTES: usize = 1_000_000;
/// How long the languages stay loaded after the last code. With their compiled patterns they
/// take some 50 MiB once TypeScript was coloured; the colours themselves stay in the cache.
const LANGUAGES_KEPT: Duration = Duration::from_secs(30);

pub type Spans = Arc<[(Range<usize>, HighlightStyle)]>;

/// Scope selectors with their colour in the dark and in the light look.
const PALETTE: &[(&str, u32, u32)] = &[
    (
        "comment, punctuation.definition.comment",
        0x737373,
        0x5c5c5c,
    ),
    (
        "string, constant.other.symbol, punctuation.definition.string, markup.inserted, \
         markup.raw",
        0x5ecc71,
        0x106a2b,
    ),
    ("constant.numeric, constant.language", 0x68cdf2, 0x0b5267),
    (
        "constant, support.constant, punctuation.definition.constant, markup.bold, \
         keyword.operator.quantifier.regexp",
        0xffd452,
        0x735b02,
    ),
    (
        "variable.other.constant, variable.language, entity.name.namespace, \
         entity.name.module, support.module, entity.name.lifetime, markup.changed",
        0xffab16,
        0x7e540e,
    ),
    (
        "keyword, storage, storage.type, storage.modifier, keyword.operator.new, \
         punctuation.section.embedded, punctuation.definition.template-expression",
        0xff678d,
        0xb12251,
    ),
    (
        "variable, meta.object-literal.key, support.variable",
        0xffa359,
        0x8f4e17,
    ),
    ("variable.parameter", 0xa3a3a3, 0x4b4b4b),
    (
        "support.function, entity.name.function, variable.function, meta.require, \
         entity.name.section, markup.heading punctuation.definition.heading",
        0x9d6afb,
        0x693acf,
    ),
    (
        "support.type, support.class, entity.name.type, entity.name.class, entity.name.struct, \
         entity.name.enum, entity.name.trait, entity.name.interface, entity.name.impl, \
         entity.other.inherited-class",
        0xd568ea,
        0x912ba7,
    ),
    (
        "keyword.operator, punctuation, meta.brace, support.type.property-name, \
         support.constant.property-value, meta.tag",
        0x636363,
        0x4b4b4b,
    ),
    (
        "keyword.operator.logical, keyword.operator.bitwise, keyword.operator.arithmetic, \
         keyword.operator.comparison, keyword.operator.relational, keyword.operator.assignment, \
         keyword.operator.increment, keyword.operator.decrement, support.type.property-name.css",
        0x08c0ef,
        0x006781,
    ),
    (
        "meta.decorator, entity.name.function.decorator, punctuation.definition.decorator, \
         variable.annotation",
        0x69b1ff,
        0x0d4c7d,
    ),
    (
        "entity.name.tag, markup.deleted, markup.heading, keyword.other.unit, \
         constant.character.entity, meta.mapping.key string, \
         meta.mapping.key string punctuation.definition.string",
        0xff855e,
        0xa43d23,
    ),
    ("entity.other.attribute-name", 0x60d199, 0x0e6944),
    ("string.regexp", 0x64d1db, 0x0d6971),
    ("constant.character.escape", 0x61d5c0, 0x0b685b),
];

/// A colour no palette has: text that no selector matched keeps the colour around it.
const UNSTYLED: Color = Color {
    r: 1,
    g: 2,
    b: 3,
    a: 4,
};

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    language: Arc<str>,
    dark: bool,
    code: Arc<str>,
}

#[derive(Default)]
struct Cache {
    /// `None` while the worker has the code.
    entries: HashMap<Key, Option<Spans>>,
    bytes: usize,
    jobs: Option<UnboundedSender<Key>>,
}

/// The colours of code, shared by the Markdown views and the diffs.
#[derive(Clone)]
pub struct Syntax {
    cache: Arc<Mutex<Cache>>,
    /// Tells the app that the worker has new colours.
    ready: UnboundedSender<()>,
    /// Not a thread of its own: tests allow no wake from a thread they do not run.
    executor: BackgroundExecutor,
}

impl Global for Syntax {}

impl Syntax {
    /// The shared colours. `changed` runs on the app each time new ones arrive; only the first
    /// call's is kept.
    pub fn installed(cx: &mut App, changed: fn(&mut App)) -> Self {
        if let Some(syntax) = cx.try_global::<Self>() {
            return syntax.clone();
        }
        let (ready, mut done) = unbounded_channel();
        cx.spawn(async move |cx| {
            while done.recv().await.is_some() {
                while done.try_recv().is_ok() {}
                cx.update(changed);
            }
        })
        .detach();
        let syntax = Self {
            cache: Arc::default(),
            ready,
            executor: cx.background_executor().clone(),
        };
        cx.set_global(syntax.clone());
        syntax
    }

    /// The colours of `code` as far as they are known.
    pub fn spans(&self, language: &str, code: &str, dark: bool) -> Spans {
        if code.len() > LONGEST_CODE || matches!(language, "" | "text" | "txt" | "plaintext") {
            return Arc::default();
        }
        let key = Key {
            language: language.into(),
            dark,
            code: code.into(),
        };
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(Some(spans)) = cache.entries.get(&key) {
            return Arc::clone(spans);
        }
        let start = start_of(&cache, &key);
        if !cache.entries.contains_key(&key) {
            if cache.entries.len() >= MOST_ENTRIES || cache.bytes >= MOST_BYTES {
                cache.entries.clear();
                cache.bytes = 0;
            }
            cache.bytes += key.code.len();
            cache.entries.insert(key.clone(), None);
            let jobs = cache.jobs.get_or_insert_with(|| self.start_worker());
            let _ = jobs.send(key);
        }
        start
    }

    fn start_worker(&self) -> UnboundedSender<Key> {
        let (jobs, asked) = unbounded_channel();
        let cache = Arc::clone(&self.cache);
        let ready = self.ready.clone();
        let executor = self.executor.clone();
        self.executor
            .spawn(work(asked, cache, ready, executor))
            .detach();
        jobs
    }
}

/// The colours of the longest known start of the code, for code that is still being written.
fn start_of(cache: &Cache, key: &Key) -> Spans {
    cache
        .entries
        .iter()
        .filter(|(known, _)| {
            known.dark == key.dark
                && known.language == key.language
                && key.code.starts_with(&*known.code)
        })
        .filter_map(|(known, spans)| Some((known.code.len(), spans.as_ref()?)))
        .max_by_key(|(length, _)| *length)
        .map(|(_, spans)| Arc::clone(spans))
        .unwrap_or_default()
}

async fn work(
    mut asked: UnboundedReceiver<Key>,
    cache: Arc<Mutex<Cache>>,
    ready: UnboundedSender<()>,
    executor: BackgroundExecutor,
) {
    let themes = [theme(false), theme(true)];
    let mut syntaxes = None;
    let mut next = asked.recv().await;
    while let Some(key) = next {
        let spans = colour(
            syntaxes.get_or_insert_with(languages),
            &themes[usize::from(key.dark)],
            &key.language,
            &key.code,
        );
        {
            let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = cache.entries.get_mut(&key) {
                *entry = Some(spans.into());
            }
        }
        match asked.try_recv() {
            Ok(more) => next = Some(more),
            Err(_) => {
                if ready.send(()).is_err() {
                    return;
                }
                next = match within(&mut asked, executor.timer(LANGUAGES_KEPT)).await {
                    Some(next) => next,
                    None => {
                        syntaxes = None;
                        asked.recv().await
                    }
                };
            }
        }
    }
}

/// What is asked next, or `None` when `time` ran out first.
async fn within(asked: &mut UnboundedReceiver<Key>, time: Task<()>) -> Option<Option<Key>> {
    let mut time = pin!(time);
    std::future::poll_fn(|context| match asked.poll_recv(context) {
        Poll::Ready(key) => Poll::Ready(Some(key)),
        Poll::Pending => time.as_mut().poll(context).map(|()| None),
    })
    .await
}

fn languages() -> SyntaxSet {
    two_face::syntax::extra_newlines()
}

fn theme(dark: bool) -> Theme {
    let scopes = PALETTE
        .iter()
        .filter_map(|(selectors, in_dark, in_light)| {
            let hex = if dark { *in_dark } else { *in_light };
            let [_, r, g, b] = hex.to_be_bytes();
            Some(ThemeItem {
                scope: ScopeSelectors::from_str(selectors).ok()?,
                style: StyleModifier {
                    foreground: Some(Color { r, g, b, a: 0xff }),
                    background: None,
                    font_style: None,
                },
            })
        })
        .collect();
    Theme {
        settings: ThemeSettings {
            foreground: Some(UNSTYLED),
            ..ThemeSettings::default()
        },
        scopes,
        ..Theme::default()
    }
}

/// The language a fence or a file's ending names.
fn find<'a>(syntaxes: &'a SyntaxSet, language: &str) -> Option<&'a SyntaxReference> {
    let alias = match language.to_ascii_lowercase().as_str() {
        "shell" | "zsh" | "shellscript" | "console" => "sh",
        "csharp" => "cs",
        "jsonc" | "json5" => "json",
        "powershell" | "pwsh" => "ps1",
        "make" => "Makefile",
        "golang" => "go",
        _ => language,
    };
    syntaxes
        .find_syntax_by_token(alias)
        .filter(|syntax| syntax.name != "Plain Text")
}

fn colour(
    syntaxes: &SyntaxSet,
    theme: &Theme,
    language: &str,
    code: &str,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut spans: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let Some(syntax) = find(syntaxes, language) else {
        return spans;
    };
    let highlighter = Highlighter::new(theme);
    let mut parser = ParseState::new(syntax);
    let mut state = HighlightState::new(&highlighter, ScopeStack::new());
    let mut offset = 0;
    for line in LinesWithEndings::from(code) {
        let start = offset;
        offset += line.len();
        if line.len() > LONGEST_LINE {
            continue;
        }
        let Ok(operations) = parser.parse_line(line, syntaxes) else {
            continue;
        };
        let mut at = start;
        for (style, text) in HighlightIterator::new(&mut state, &operations, line, &highlighter) {
            let range = at..at + text.len();
            at = range.end;
            if style.foreground == UNSTYLED || range.is_empty() {
                continue;
            }
            let Color { r, g, b, .. } = style.foreground;
            let shown = HighlightStyle {
                color: Some(terminal::color((r, g, b))),
                font_style: style
                    .font_style
                    .contains(SyntectFont::ITALIC)
                    .then_some(FontStyle::Italic),
                ..HighlightStyle::default()
            };
            match spans.last_mut() {
                Some((last, same)) if last.end == range.start && *same == shown => {
                    last.end = range.end;
                }
                _ => spans.push((range, shown)),
            }
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    fn colour_at(spans: &[(Range<usize>, HighlightStyle)], at: usize) -> Option<u32> {
        let (_, style) = spans.iter().find(|(range, _)| range.contains(&at))?;
        let color = gpui_kit::Rgba::from(style.color?);
        let byte = |part: f32| (part * 255.).round() as u32;
        Some(byte(color.r) << 16 | byte(color.g) << 8 | byte(color.b))
    }

    #[test]
    fn code_has_the_colours_of_the_web() {
        let code = "// note\nlet name = \"demo\";\n";
        for (dark, comment, keyword, string) in [
            (true, 0x737373, 0xff678d, 0x5ecc71),
            (false, 0x5c5c5c, 0xb12251, 0x106a2b),
        ] {
            let spans = colour(&languages(), &theme(dark), "ts", code);
            let at = |text: &str| code.find(text).and_then(|at| colour_at(&spans, at));
            assert_eq!(at("// note"), Some(comment));
            assert_eq!(at("let"), Some(keyword));
            assert_eq!(at("demo"), Some(string));
        }
    }

    #[test]
    fn an_unknown_language_stays_plain() {
        assert!(
            colour(
                &languages(),
                &theme(true),
                "nothing-knows-this",
                "let a = 1;"
            )
            .is_empty()
        );
    }

    #[gpui_kit::test]
    fn code_is_coloured_again_after_the_languages_were_let_go(cx: &mut gpui_kit::TestAppContext) {
        let syntax = cx.update(|cx| Syntax::installed(cx, |_| {}));
        for code in ["let a = 1;\n", "let b = 2;\n"] {
            assert!(syntax.spans("ts", code, true).is_empty());
            cx.run_until_parked();
            assert!(!syntax.spans("ts", code, true).is_empty());
            cx.executor().advance_clock(LANGUAGES_KEPT * 2);
            cx.run_until_parked();
        }
    }
}
