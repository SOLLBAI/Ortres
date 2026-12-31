//! The part of a thought that shows above what the agent does now (`liveThoughtLine` in
//! `work-log/presentation.ts` of the web app).

/// `THOUGHT_PREVIEW_SOURCE_MAX_LENGTH`
const MAX_SOURCE_CHARS: usize = 8_192;

/// The bold line some models start a thought with.
fn heading(text: &str) -> Option<&str> {
    let (heading, after) = text.trim_start().strip_prefix("**")?.split_once("**")?;
    let is_plain = !heading.is_empty() && !heading.contains(['*', '\r', '\n']);
    let after = after.trim_start_matches([' ', '\t']);
    let after = after.strip_prefix('\r').unwrap_or(after);
    (is_plain && (after.is_empty() || after.starts_with('\n'))).then_some(heading)
}

fn without_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let link = rest[open + 1..].split_once(']').and_then(|(words, tail)| {
            let (_, tail) = tail.strip_prefix('(')?.split_once(')')?;
            Some((words, tail))
        });
        let Some((words, tail)) = link else {
            out.push_str(&rest[..=open]);
            rest = &rest[open + 1..];
            continue;
        };
        let before = &rest[..open];
        out.push_str(before.strip_suffix('!').unwrap_or(before));
        out.push_str(words);
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Without the mark of a heading or a list.
fn without_marker(line: &str) -> &str {
    let text = line.trim_start_matches([' ', '\t']);
    let digits = text.trim_start_matches(|c: char| c.is_ascii_digit());
    let hashes = text.trim_start_matches('#');
    let after = if digits.len() < text.len() {
        digits.strip_prefix('.')
    } else if (1..=6).contains(&(text.len() - hashes.len())) {
        Some(hashes)
    } else {
        text.strip_prefix(['-', '*', '+'])
    };
    match after {
        Some(after) if after.starts_with([' ', '\t']) => after.trim_start_matches([' ', '\t']),
        _ => line,
    }
}

/// Without `*` and `_` around words, as opposed to those inside them.
fn without_emphasis(text: &str) -> String {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut before = None;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        let opens =
            matches!(c, '*' | '_') && before.is_none_or(|before| !is_word(before) && before != '*');
        let end = after.find(['*', '_', '\n']).filter(|end| opens && *end > 0);
        let inner = end.filter(|end| {
            let next = after[end + 1..].chars().next();
            !after[*end..].starts_with('\n')
                && next.is_none_or(|next| !is_word(next) && next != '*')
        });
        if let Some(end) = inner {
            out.push_str(&after[..end]);
            rest = &after[end + 1..];
            // The mark that closed one does not open the next.
            before = Some('*');
        } else {
            out.push(c);
            rest = after;
            before = Some(c);
        }
    }
    out
}

fn first_sentence(text: &str) -> &str {
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let is_wide = matches!(c, '。' | '！' | '？');
        if !is_wide && !matches!(c, '.' | '?' | '!') {
            continue;
        }
        let closes = |c: char| {
            matches!(c, '"' | '\'' | '”' | '’' | ')')
                || (is_wide && matches!(c, '）' | '」' | '』' | ']'))
        };
        let mut end = at + c.len_utf8();
        if let Some((_, quote)) = chars.peek().filter(|(_, next)| closes(*next)) {
            end += quote.len_utf8();
        }
        if is_wide || text[end..].starts_with(char::is_whitespace) {
            return &text[..end];
        }
    }
    text
}

pub fn line(thought: &str) -> String {
    let end = thought.char_indices().nth(MAX_SOURCE_CHARS);
    let thought = end.map_or(thought, |(end, _)| &thought[..end]);
    let heading = heading(thought);
    let text = without_links(heading.unwrap_or(thought));
    let lines: Vec<&str> = text.split('\n').map(without_marker).collect();
    let text = lines.join("\n").replace('`', "");
    let text = without_emphasis(&text.replace("**", "").replace("~~", ""));
    let words: Vec<&str> = text.split_whitespace().collect();
    let text = words.join(" ");
    if heading.is_some() {
        return text;
    }
    first_sentence(&text).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_heading_or_the_first_sentence() {
        for (thought, shown) in [
            (
                "**Reading the plan**\n\nNow I look. Then.",
                "Reading the plan",
            ),
            ("  **Plan**  \r\nmore", "Plan"),
            ("**Bold** start. Then more.", "Bold start."),
            ("Look at `a.rs` first. Then b.", "Look at a.rs first."),
            ("See [the docs](https://a.b/c). Next", "See the docs."),
            ("![shot](x.png) shows it", "shot shows it"),
            ("an array[0] stays", "an array[0] stays"),
            ("- one\n- two", "one two"),
            ("## Title\n1. first", "Title first"),
            (
                "*really* _so_ snake_case_name 2*3*4",
                "really so snake_case_name 2*3*4",
            ),
            ("He said \"stop.\" Then", "He said \"stop.\""),
            ("version 1.2 works! Yes", "version 1.2 works!"),
            ("先看代码。然后", "先看代码。"),
            ("no end", "no end"),
            ("  \n", ""),
        ] {
            assert_eq!(line(thought), shown, "{thought}");
        }
        let long = "đ".repeat(2 * MAX_SOURCE_CHARS);
        assert_eq!(line(&long).chars().count(), MAX_SOURCE_CHARS);
    }
}
