//! A Markdown parser: CommonMark, GFM and the Codex directives, with positions that count
//! UTF-16 units.
//!
//! A port of micromark 4.0.2 and mdast-util-from-markdown 2.0.3 with their GFM and directive
//! extensions, as pinned by `packages/shared`. Each file names its sources and keeps their
//! states and order, so that both can be compared side by side. Parsing never fails: every
//! text is Markdown.
//!
//! The original work is under this license:
//!
//! > (The MIT License)
//! >
//! > Copyright (c) Titus Wormer <tituswormer@gmail.com>
//! >
//! > Permission is hereby granted, free of charge, to any person obtaining
//! > a copy of this software and associated documentation files (the
//! > 'Software'), to deal in the Software without restriction, including
//! > without limitation the rights to use, copy, modify, merge, publish,
//! > distribute, sublicense, and/or sell copies of the Software, and to
//! > permit persons to whom the Software is furnished to do so, subject to
//! > the following conditions:
//! >
//! > The above copyright notice and this permission notice shall be
//! > included in all copies or substantial portions of the Software.
//! >
//! > THE SOFTWARE IS PROVIDED 'AS IS', WITHOUT WARRANTY OF ANY KIND,
//! > EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
//! > MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
//! > IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
//! > CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
//! > TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
//! > SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

mod character;
mod code;
mod constructs;
mod container;
mod decode;
mod directive;
mod entities;
mod factories;
mod flow;
mod from_markdown;
mod gfm_autolink_literal;
mod gfm_footnote;
mod gfm_strikethrough;
mod gfm_table;
mod gfm_task_list_item;
mod html;
mod initialize;
mod label;
mod preprocess;
mod subtokenize;
mod text;
mod token;
mod tokenizer;

pub use constructs::{ParseOptions, WindowsPaths};
pub use decode::{decode_string, starts_a_character_reference};

use crate::markdown_pipeline::MarkdownAstNode;
use crate::markdown_pipeline::gfm_autolink_literal::transform_gfm_autolink_literals;
use initialize::Initial;
use token::Point;
use tokenizer::{Parser, Tokenizer};

pub fn from_markdown(value: &str, options: ParseOptions) -> MarkdownAstNode {
    let mut parser = Parser {
        options,
        codes: preprocess::preprocess(value),
        ..Parser::default()
    };
    let start = Point {
        line: 1,
        column: 1,
        ..Point::default()
    };
    let mut document = Tokenizer::new(&mut parser, Initial::Document, start);
    let everything = (0, parser.codes.len());
    document.write(&mut parser, &[everything], true);
    let events = subtokenize::postprocess(document.events, &mut parser);
    let mut tree = from_markdown::compile(events, &mut parser);
    if options.gfm {
        transform_gfm_autolink_literals(&mut tree);
    }
    tree
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::decode::{decode_numeric_character_reference, parse_entities_in_attribute};
    use super::*;

    const GFM: ParseOptions = ParseOptions {
        gfm: true,
        single_tilde: true,
        codex_directives: false,
        windows_paths: WindowsPaths::Decode,
    };
    const CHAT: ParseOptions = ParseOptions {
        codex_directives: true,
        windows_paths: WindowsPaths::Keep,
        ..GFM
    };

    /// Trees that `remark-parse` 11.0.0 made with the plugins of `markdownPipeline.ts`.
    #[test]
    fn builds_the_trees_the_javascript_builds() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/markdown/trees.json"
        );
        let cases: Vec<Value> =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(cases.len() > 50);
        for case in &cases {
            let markdown = case["markdown"].as_str().unwrap();
            let options = match case["options"].as_str().unwrap() {
                "commonmark" => ParseOptions::default(),
                "gfm" => GFM,
                "noSingleTilde" => ParseOptions {
                    single_tilde: false,
                    ..GFM
                },
                "chat" => CHAT,
                other => panic!("unknown options {other}"),
            };
            let tree = serde_json::to_value(from_markdown(markdown, options)).unwrap();
            assert_eq!(tree, case["tree"], "{markdown:?}");
        }
    }

    #[test]
    fn labels_and_titles_lose_path_escapes_only_when_all_are_kept() {
        let link = |windows_paths| {
            let options = ParseOptions {
                windows_paths,
                ..GFM
            };
            let tree = from_markdown(r"[a](C:\x\.y 't') C:\x\.y", options);
            let children = tree.children.unwrap().remove(0).children.unwrap();
            let url = children[0].url.clone().unwrap();
            (url, children[1].value.clone().unwrap())
        };
        assert_eq!(
            link(WindowsPaths::Decode),
            (r"C:\x.y".into(), r" C:\x.y".into())
        );
        assert_eq!(
            link(WindowsPaths::Keep),
            (r"C:\x\.y".into(), r" C:\x\.y".into())
        );
        assert_eq!(
            link(WindowsPaths::KeepInProse),
            (r"C:\x.y".into(), r" C:\x\.y".into())
        );
    }

    #[test]
    fn nesting_past_the_limit_stays_source_text() {
        let mut node = from_markdown(&">".repeat(5000), GFM);
        let mut depth = 0;
        while let Some(child) = node.children.as_mut().and_then(Vec::pop) {
            node = child;
            depth += 1;
        }
        assert_eq!(depth, 257);
        assert_eq!(node.node_type, "text");
        assert_eq!(node.value, Some(">".repeat(5000 - 255)));
    }

    #[test]
    fn any_text_is_markdown() {
        const PARTS: [&str; 40] = [
            "a",
            " ",
            "    ",
            "\t",
            "\n",
            "\r\n",
            "\r",
            "*",
            "**",
            "_",
            "~",
            "`",
            "```",
            "[",
            "]",
            "(",
            ")",
            "<",
            ">",
            "!",
            "[^",
            "]:",
            "{",
            "}",
            "#",
            "-",
            "=",
            "1.",
            "&amp;",
            "&",
            "|",
            "\\",
            ":",
            ":codex-followup",
            "::artifact-template",
            "\"",
            "http://a.b",
            "a@b.c",
            "😀",
            "\0",
        ];
        let mut state = 88_172_645_463_325_252_u64;
        let mut next = |limit: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % 1_000_003).unwrap() % limit
        };
        for _ in 0..5000 {
            let markdown: String = (0..=next(30)).map(|_| PARTS[next(PARTS.len())]).collect();
            let tree = from_markdown(&markdown, CHAT);
            let end = tree.position.unwrap().end.offset.unwrap();
            assert!(end <= markdown.encode_utf16().count(), "{markdown:?}");
        }
    }

    #[test]
    fn decodes_references_and_escapes_once() {
        assert_eq!(
            decode_string(r"\*\a &amp;amp; &#x41;&#65; &nope; &AMP &ngE; &#0;"),
            "*\\a &amp; AA &nope; &AMP \u{2267}\u{338} \u{fffd}"
        );
        assert_eq!(decode_string("&"), "&");
        assert_eq!(decode_string("&#xD800;&#x110000;"), "\u{fffd}\u{fffd}");
        assert_eq!(decode_numeric_character_reference("10", 10), '\n');
        assert_eq!(decode_numeric_character_reference("80", 16), '\u{fffd}');
    }

    #[test]
    fn decodes_attributes_as_html_does() {
        assert_eq!(
            parse_entities_in_attribute("&amp;&quot;&notit;&not;&copy &copy=1 &copyx &#x80;&#65 &"),
            "&\"&notit;¬© &copy=1 &copyx €A &"
        );
    }
}
