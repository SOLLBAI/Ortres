//! Cuts long messages into rows, so a frame lays out only the parts on screen.

use std::ops::Range;

/// A message shorter than this stays one row.
const PIECE_BYTES: usize = 1_500;

struct Fence {
    mark: u8,
    length: usize,
    indent: usize,
}

fn fence_run(line: &str) -> Option<(u8, usize, usize)> {
    let body = line.trim_start_matches(' ');
    let mark = *body.as_bytes().first()?;
    let length = body.bytes().take_while(|byte| *byte == mark).count();
    (matches!(mark, b'`' | b'~') && length >= 3).then_some((mark, length, line.len() - body.len()))
}

/// Whether a line after a blank one begins a new top-level block, whatever came before it.
fn starts_block(line: &str) -> bool {
    line.starts_with('#') || line.starts_with(|first: char| first.is_alphabetic())
}

/// Ranges of `text` that render the same alone as together. Text with link definitions or raw
/// HTML, whose effect can cross blank lines, stays whole.
pub fn split(text: &str) -> Vec<Range<usize>> {
    let whole = || std::iter::once(0..text.len()).collect();
    if text.len() <= PIECE_BYTES {
        return whole();
    }
    let mut pieces = Vec::new();
    let mut fence: Option<Fence> = None;
    let (mut start, mut at, mut after_blank) = (0, 0, false);
    for line in text.split_inclusive('\n') {
        let blank = line.trim().is_empty();
        match (&fence, fence_run(line)) {
            (Some(open), Some((mark, length, indent))) => {
                let bare = line.trim().bytes().all(|byte| byte == mark);
                if mark == open.mark && length >= open.length && indent <= open.indent + 3 && bare {
                    fence = None;
                }
            }
            (None, Some((mark, length, indent))) => {
                fence = Some(Fence {
                    mark,
                    length,
                    indent,
                });
            }
            (None, None) => {
                let body = line.trim_start();
                if body.starts_with('<') || (body.starts_with('[') && body.contains("]:")) {
                    return whole();
                }
                if after_blank && at - start >= PIECE_BYTES && starts_block(line) {
                    pieces.push(start..at);
                    start = at;
                }
            }
            (Some(_), None) => {}
        }
        after_blank = blank;
        at += line.len();
    }
    pieces.push(start..text.len());
    pieces
}

/// `lineBreaks` of the web app's user messages: a single newline breaks the line. `None` when
/// the text needs no change.
pub fn with_line_breaks(text: &str) -> Option<String> {
    let mut lines = text.lines().peekable();
    let (mut out, mut changed, mut fenced) = (String::new(), false, false);
    while let Some(line) = lines.next() {
        let is_fence = fence_run(line).is_some();
        out.push_str(line);
        if let Some(next) = lines.peek() {
            if !fenced && !is_fence && !line.trim().is_empty() && !next.trim().is_empty() {
                out.push_str("  ");
                changed = true;
            }
            out.push('\n');
        }
        fenced ^= is_fence;
    }
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paragraph(word: &str) -> String {
        format!("{}\n\n", vec![word; 400].join(" "))
    }

    #[test]
    fn cuts_long_text_between_blocks_and_loses_nothing() {
        let text = format!(
            "# One\n\n{}{}## Two\n\nend",
            paragraph("alpha"),
            paragraph("beta")
        );
        let pieces = split(&text);
        let parts: Vec<&str> = pieces.iter().map(|piece| &text[piece.clone()]).collect();
        assert_eq!(parts.concat(), text);
        assert_eq!(parts.len(), 3);
        assert!(parts[1].starts_with("beta") && parts[2].starts_with("## Two"));
    }

    #[test]
    fn never_cuts_inside_a_code_block_or_a_list() {
        let code = format!("```rust\n{}```\n", "let x = 1;\n\nnext\n\n".repeat(300));
        assert_eq!(split(&code).len(), 1);
        let nested = format!("- item\n\n  ~~~\n{}  ~~~\n", "a\n\nb\n\n".repeat(400));
        assert_eq!(split(&nested).len(), 1);
        let list = "- item\n\n  more\n\n".repeat(300);
        assert_eq!(split(&list).len(), 1);
    }

    #[test]
    fn keeps_text_whole_when_a_definition_or_html_reaches_across_blocks() {
        for tail in ["[x]: https://example.com", "<details>"] {
            let text = format!("{}{}{tail}", paragraph("alpha"), paragraph("beta"));
            assert_eq!(split(&text).len(), 1, "{tail}");
        }
    }

    #[test]
    fn breaks_single_newlines_outside_code() {
        assert_eq!(with_line_breaks("one\n\ntwo"), None);
        assert_eq!(
            with_line_breaks("a\nb\n\n```\nx\ny\n```").as_deref(),
            Some("a  \nb\n\n```\nx\ny\n```")
        );
    }
}
