//! The `@`, `/`, `$` and `#` menus of the message box and the Markdown links mentions become,
//! from `packages/shared/src/composerTrigger.ts`. Offsets are UTF-8 byte offsets.

use std::sync::LazyLock;

use regex::Regex;

use crate::codex_file_citations::{parse_markdown_file_link, starts_with_scheme_or_root};
use crate::js_text::js_trim;

static PULL_REQUEST: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?:^|\p{Ps})#([\p{L}\p{N}][\p{L}\p{N}_-]*)?$").ok());
static CURRENCY_SYMBOL: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^\p{Sc}").ok());
static CURRENCY_AMOUNT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"^\.?[0-9][0-9,._]*(?:[kKmMbBtT]|[eE][0-9]+)?(?:[-–](?:\p{Sc})?(?:[0-9][0-9,._]*(?:[kKmMbBtT]|[eE][0-9]+)?)?)?[+%]?(?:/[A-Za-z]*)?[.,;:!?)]*$").ok()
});
static SLASH_COMMAND: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^/[A-Za-z0-9_:-]+(?:\s|$)").ok());
static COLON_SKILL: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^:(?=[\p{L}\p{N}_-]|$)(\S*)$").ok());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerTriggerKind {
    Path,
    PullRequest,
    SlashCommand,
    Skill,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerTrigger {
    pub kind: ComposerTriggerKind,
    pub query: String,
    /// `rangeStart`
    pub range_start: usize,
    /// `rangeEnd`
    pub range_end: usize,
}

/// `composerFileLinkBasename`
pub fn composer_file_link_basename(path: &str) -> &str {
    path.rfind(['/', '\\'])
        .map_or(path, |index| &path[index + 1..])
}

fn escape_markdown_link_label(label: &str) -> String {
    let mut escaped = String::with_capacity(label.len());
    for ch in label.chars() {
        if matches!(ch, '\\' | '[' | ']' | '*' | '_' | '&') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

/// `encodeURI`, then `( ) & # ? \`, which `encodeURI` keeps or a Markdown parser would read.
pub(crate) fn encode_markdown_link_destination(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b";,/:@=+$-_.!~*'".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

/// A relative destination the parser rejects (`C%23/Program.cs`) gets `./`.
pub(crate) fn needs_dot_slash_prefix(path: &str) -> bool {
    !path.is_empty()
        && !parse_markdown_file_link(&encode_markdown_link_destination(path))
        && !starts_with_scheme_or_root(path)
}

/// `serializeComposerFileLink`
pub fn serialize_composer_file_link(path: &str) -> String {
    let label = escape_markdown_link_label(composer_file_link_basename(path));
    let destination = encode_markdown_link_destination(path);
    let prefix = if needs_dot_slash_prefix(path) {
        "./"
    } else {
        ""
    };
    format!("[{label}]({prefix}{destination})")
}

fn is_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\n' | '\t' | '\r')
}

fn is_match(pattern: &LazyLock<Option<Regex>>, text: &str) -> bool {
    pattern.as_ref().is_some_and(|regex| regex.is_match(text))
}

/// The length of the currency symbol `text` starts with.
pub fn currency_symbol_len(text: &str) -> Option<usize> {
    CURRENCY_SYMBOL
        .as_ref()?
        .find(text)
        .map(|found| found.end())
}

/// `detectComposerTrigger`
pub fn detect_composer_trigger(text: &str, cursor: usize) -> Option<ComposerTrigger> {
    let before = text.get(..cursor)?;
    let range_start = before.rfind(is_whitespace).map_or(0, |index| index + 1);
    let token = &before[range_start..];
    let trigger = |kind, query: &str, range_start| {
        Some(ComposerTrigger {
            kind,
            query: query.to_owned(),
            range_start,
            range_end: cursor,
        })
    };
    if let Some(query) = token.strip_prefix('/') {
        // A second slash or backslash makes the whole word a path, even when the caret precedes it.
        let end = text[cursor..]
            .find(is_whitespace)
            .map_or(text.len(), |index| cursor + index);
        let is_path = text[range_start + 1..end].contains(['/', '\\']);
        return (!is_path)
            .then(|| trigger(ComposerTriggerKind::SlashCommand, query, range_start))
            .flatten();
    }
    if let Some(found) = COLON_SKILL.as_ref().and_then(|regex| regex.captures(token)) {
        let query = found.get(1).map_or("", |query| query.as_str());
        return trigger(ComposerTriggerKind::Skill, query, range_start);
    }
    let symbol = currency_symbol_len(token);
    if symbol.is_none()
        && !token.starts_with('@')
        && let Some(found) = PULL_REQUEST
            .as_ref()
            .and_then(|regex| regex.captures(token))
    {
        let query = found.get(1).map_or("", |query| query.as_str());
        let start = cursor - query.len() - 1;
        return trigger(ComposerTriggerKind::PullRequest, query, start);
    }
    if let Some(symbol) = symbol {
        let query = &token[symbol..];
        // `$5`, `$10k`, `$5-10`, `$5–$10`, `$1,000+` and `$20/month` are money, not skills;
        // partial prices (`$5-`, `$20/`) match so the menu does not flash mid-typing.
        return (!is_match(&CURRENCY_AMOUNT, query))
            .then(|| trigger(ComposerTriggerKind::Skill, query, range_start))
            .flatten();
    }
    // A word-leading `(` opens the mention, as in `(@src`; the range begins at the `@`.
    let (at_offset, query) = if let Some(query) = token.strip_prefix('@') {
        (0, query)
    } else if let Some(query) = token.strip_prefix("(@") {
        // The `)` that closes `(@src/a.ts)` ends the mention; `(@app/(home)/a.ts` keeps its own pair.
        if query.matches(')').count() > query.matches('(').count() {
            return None;
        }
        (1, query)
    } else {
        return None;
    };
    trigger(ComposerTriggerKind::Path, query, range_start + at_offset)
}

/// Keeps an active `@` path query open across spaces while `matches` says a suggestion matches it.
pub fn continue_composer_trigger(
    active: &ComposerTrigger,
    text: &str,
    cursor: usize,
    matches: impl Fn(&str) -> bool,
) -> Option<ComposerTrigger> {
    if active.kind != ComposerTriggerKind::Path || cursor <= active.range_start {
        return None;
    }
    let before = text.get(..cursor)?;
    let active_text = format!("@{}", active.query);
    let kept_end = active.range_end.min(cursor);
    if kept_end < active.range_start
        || before.get(active.range_start..kept_end)
            != active_text.get(..kept_end - active.range_start)
    {
        return None;
    }
    let query = before.get(active.range_start + 1..)?;
    if query.starts_with(is_whitespace)
        || query
            .chars()
            .any(|ch| matches!(ch, '\n' | '\r' | '\t' | '\u{FFFC}' | '@'))
    {
        return None;
    }
    if !matches(query) {
        return None;
    }
    Some(ComposerTrigger {
        kind: ComposerTriggerKind::Path,
        query: query.to_owned(),
        range_start: active.range_start,
        range_end: cursor,
    })
}

/// `isSlashCommand`, for a message without attachments.
pub fn is_slash_command(text: &str) -> bool {
    is_match(&SLASH_COMMAND, js_trim(text))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn serializes_paths_as_links_a_markdown_parser_reads_back() {
        for (path, link) in [
            ("src/index.ts", "[index.ts](src/index.ts)"),
            (
                "docs/My File (draft).md",
                "[My File (draft).md](docs/My%20File%20%28draft%29.md)",
            ),
            (
                "C:\\repo\\src\\index.ts",
                "[index.ts](C:%5Crepo%5Csrc%5Cindex.ts)",
            ),
            ("@scope/package.json", "[package.json](@scope/package.json)"),
            ("C#/Program.cs", "[Program.cs](./C%23/Program.cs)"),
            ("pkg/__init__.py", "[\\_\\_init\\_\\_.py](pkg/__init__.py)"),
            (
                "ghi chú/việc.md",
                "[việc.md](ghi%20ch%C3%BA/vi%E1%BB%87c.md)",
            ),
        ] {
            assert_eq!(serialize_composer_file_link(path), link);
        }
    }

    fn at_end(text: &str) -> Option<ComposerTrigger> {
        detect_composer_trigger(text, text.len())
    }

    fn found(text: &str) -> Option<(ComposerTriggerKind, String, usize)> {
        at_end(text).map(|trigger| (trigger.kind, trigger.query, trigger.range_start))
    }

    #[test]
    fn finds_the_mention_the_cursor_is_in() {
        use ComposerTriggerKind::Path;
        assert_eq!(
            found("Please check @src/com"),
            Some((Path, "src/com".to_owned(), 13))
        );
        assert_eq!(found("xem\n@"), Some((Path, String::new(), 4)));
        assert_eq!(found("mail a@b.c"), None);
        assert_eq!(found("@src done"), None);
        assert_eq!(detect_composer_trigger("@src done", 3).unwrap().query, "sr");
    }

    #[test]
    fn opens_a_path_trigger_after_an_opening_parenthesis() {
        use ComposerTriggerKind::Path;
        for (text, query) in [
            ("see (@src", "src"),
            ("(@app/(home)/a.ts", "app/(home)/a.ts"),
        ] {
            let trigger = at_end(text).expect(text);
            assert_eq!(
                (
                    trigger.kind,
                    trigger.query,
                    trigger.range_start,
                    trigger.range_end
                ),
                (
                    Path,
                    query.to_owned(),
                    text.find('@').expect("@"),
                    text.len()
                )
            );
        }
        for text in ["(@src/app.ts)", "foo(@bar", "mail a@b.c"] {
            assert_eq!(at_end(text), None, "{text}");
        }
    }

    // TS: "keeps the path in %j out of the slash menu"
    #[test]
    fn keeps_paths_out_of_the_slash_menu() {
        for (text, cursor) in [
            ("Run /tmp/build.sh", 17),
            ("/etc/hosts", 10),
            ("Use /etc/hosts now", 7),
            ("cmd /foo\\bar", 12),
            ("/Windows\\System32", 17),
        ] {
            assert_eq!(detect_composer_trigger(text, cursor), None, "{text}");
        }
    }

    #[test]
    fn detects_slash_commands_anywhere_in_the_text() {
        use ComposerTriggerKind::SlashCommand;
        for (text, start) in [
            ("/model", 0),
            ("Question\n/MODEL", 9),
            ("Use /", 4),
            ("Use /review", 4),
        ] {
            let query = text[start + 1..].to_owned();
            assert_eq!(found(text), Some((SlashCommand, query, start)));
        }
        for text in [
            "/Model opus",
            "Use/review",
            "https://example.com/review",
            "Use /review ",
        ] {
            assert_eq!(found(text), None, "{text}");
        }
    }

    #[test]
    fn keeps_brackets_outside_the_pull_request_range() {
        for (prefix, query, suffix) in [
            ("", "", ""),
            ("Compare ", "8737", ""),
            ("Compare (", "", ")"),
            ("Compare(", "fix-name", ")"),
            ("((", "fix_name", "))"),
            ("[", "8737", "]"),
            ("{", "8737", "}"),
            ("【", "修正", "】"),
        ] {
            let text = format!("{prefix}#{query}");
            let trigger = detect_composer_trigger(&format!("{text}{suffix}"), text.len());
            assert_eq!(
                trigger,
                Some(ComposerTrigger {
                    kind: ComposerTriggerKind::PullRequest,
                    query: query.to_owned(),
                    range_start: prefix.len(),
                    range_end: text.len(),
                })
            );
        }
        for text in [
            "# Heading",
            "issue#123",
            "https://example.com/#123",
            "(#123)",
            "[issue#123",
            "[#_fix",
            "]#123",
        ] {
            assert_eq!(found(text), None, "{text}");
        }
    }

    #[test]
    fn keeps_explicit_completion_before_a_number_sign() {
        use ComposerTriggerKind::{Path, Skill};
        assert_eq!(found("Use @src/(#1"), Some((Path, "src/(#1".to_owned(), 4)));
        assert_eq!(
            found("Use $review(#1"),
            Some((Skill, "review(#1".to_owned(), 4))
        );
    }

    #[test]
    fn detects_the_colon_skill_form_but_not_clock_times() {
        use ComposerTriggerKind::Skill;
        for (text, query) in [
            (":", ""),
            (":review", "review"),
            ("Use :2fa", "2fa"),
            ("Use :123", "123"),
        ] {
            let start = text.rfind(':').unwrap();
            assert_eq!(found(text), Some((Skill, query.to_owned(), start)));
        }
        for text in ["time 12:30", "Looks :(", "http://example.com", "::"] {
            assert_eq!(found(text), None, "{text}");
        }
    }

    #[test]
    fn detects_skills_but_not_amounts() {
        use ComposerTriggerKind::Skill;
        for prefix in ["$", "€", "𑿝"] {
            assert_eq!(
                found(&format!("Use {prefix}review")),
                Some((Skill, "review".to_owned(), 4))
            );
        }
        for text in ["$", "$1password", "$2fa"] {
            assert_eq!(found(text), Some((Skill, text[1..].to_owned(), 0)));
        }
        for text in [
            "budget $9.99",
            "only $.99",
            "about €20",
            "raise $10k",
            "$1,000",
            "£2e6",
            "raise $10k.",
            "$20/month",
            "$20/",
            "$5-10",
            "$5-",
            "$5–$10",
            "$1,000+",
            "$5-$10).",
        ] {
            assert_eq!(found(text), None, "{text}");
        }
    }

    #[test]
    fn keeps_a_mention_open_across_spaces_while_a_name_matches() {
        use ComposerTriggerKind::Path;
        let active = |query: &str, range_end| ComposerTrigger {
            kind: Path,
            query: query.to_owned(),
            range_start: 0,
            range_end,
        };
        let files = |query: &str| {
            "Foreign Subsidiaries Motion Video"
                .to_lowercase()
                .contains(&query.to_lowercase())
        };
        let previous = active("Foreign", 8);
        let continued = |text: &str| continue_composer_trigger(&previous, text, text.len(), files);
        assert_eq!(
            continued("@Foreign S"),
            Some(ComposerTrigger {
                kind: Path,
                query: "Foreign S".to_owned(),
                range_start: 0,
                range_end: 10,
            })
        );
        assert_eq!(
            continued("@Foreign Subsidiaries"),
            Some(ComposerTrigger {
                kind: Path,
                query: "Foreign Subsidiaries".to_owned(),
                range_start: 0,
                range_end: 21,
            })
        );
        assert_eq!(continued("@Foreign notes"), None);
        assert_eq!(continued("@Foreign\nSubsidiaries"), None);
        assert_eq!(continued("@Foreign @Subsidiaries"), None);
        assert_eq!(continued("@ Foreign"), None);

        let continued = continue_composer_trigger(&active("Foreign ", 9), "@Foreign S", 10, files);
        assert_eq!(continued.unwrap().query, "Foreign S");
    }

    #[test]
    fn tells_a_command_from_a_path() {
        assert!(is_slash_command(" /context all") && is_slash_command("/compact"));
        assert!(!is_slash_command("/src/a.ts") && !is_slash_command("see /compact"));
    }
}
