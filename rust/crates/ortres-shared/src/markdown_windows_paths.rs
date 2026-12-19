#![allow(dead_code)]

//! Port of `packages/shared/src/markdownWindowsPaths.ts`.

use std::collections::HashMap;

use ortres_paths::is_windows_absolute_path;
use serde_json::Value;

/// `DestinationCompileContext`: `stack` holds `{ type, url? }` nodes; `decoded` is `resume()` and
/// `authored` is `sliceSerialize(token)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DestinationCompileContext {
    pub stack: Vec<Value>,
}

/// `EscapeCompileContext`: `stack` holds `{ type, children?: [{ type, value? }] }` nodes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EscapeCompileContext {
    pub stack: Vec<Value>,
    word_scans: HashMap<usize, (usize, usize)>,
}

pub const WHITESPACE: &str = r"\s";

/// `unified` `Processor` stand-in: holds the data object plugins register `fromMarkdownExtensions`
/// entries on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Processor {
    data: ProcessorData,
}

impl Processor {
    pub fn new() -> Self {
        Self {
            data: ProcessorData {
                from_markdown_extensions: Vec::new(),
            },
        }
    }

    pub fn data(&mut self) -> &mut ProcessorData {
        &mut self.data
    }
}

/// `this.data()`: the fields `remarkKeepWindowsPaths` and `remarkKeepWindowsProsePaths` extend.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessorData {
    pub from_markdown_extensions: Vec<FromMarkdownExtension>,
}

/// A micromark `fromMarkdown` extension registered by a remark plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FromMarkdownExtension {
    pub exit: ExitHandlers,
}

/// The `exit` handlers a Windows path plugin registers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExitHandlers {
    pub character_escape: Option<CharacterEscapeHandler>,
    pub resource_destination_string: Option<DestinationHandler>,
    pub definition_destination_string: Option<DestinationHandler>,
}

/// `keepWindowsPathEscape` / `keepWindowsProsePathEscape` as registered exit handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CharacterEscapeHandler {
    KeepWindowsPathEscape,
    KeepWindowsProsePathEscape,
}

/// `keepWindowsPathDestination` as a registered destination exit handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestinationHandler {
    KeepWindowsPathDestination,
}

fn is_js_space(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{000b}' | '\u{000c}' | '\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn is_word_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

/// `decodeString` from `micromark-util-decode-string`: backslash punctuation escapes and
/// character references are decoded once.
pub fn decode_string(value: &str) -> String {
    let characters: Vec<char> = value.chars().collect();
    let mut decoded = String::with_capacity(value.len());
    let mut index = 0usize;
    while index < characters.len() {
        let character = characters[index];
        if character == '\\'
            && let Some(next) = characters.get(index + 1)
            && next.is_ascii_punctuation()
        {
            decoded.push(*next);
            index += 2;
            continue;
        }
        if character == '&'
            && let Some((replacement, consumed)) = decode_reference(&characters[index..])
        {
            decoded.push(replacement);
            index += consumed;
            continue;
        }
        decoded.push(character);
        index += 1;
    }
    decoded
}

fn decode_reference(characters: &[char]) -> Option<(char, usize)> {
    let mut end = 1usize;
    while end < characters.len() && end <= 32 {
        let character = characters[end];
        if character == ';' {
            let reference: String = characters[1..end].iter().collect();
            let decoded = if let Some(hex) = reference
                .strip_prefix("#x")
                .or_else(|| reference.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(decimal) = reference.strip_prefix('#') {
                decimal.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                match reference.as_str() {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some('\u{00a0}'),
                    _ => None,
                }
            };
            return decoded.map(|decoded| (decoded, end + 1));
        }
        if !character.is_ascii_alphanumeric() && character != '#' {
            return None;
        }
        end += 1;
    }
    None
}

fn destination_url(decoded: &str, authored: &str) -> String {
    if is_windows_absolute_path(authored) {
        decode_string(&authored.replace('\\', "\\\\"))
    } else {
        decoded.to_string()
    }
}

/// `keepWindowsPathDestination`: keeps a Windows drive/UNC destination as written by decoding the
/// explicitly doubled backslashes once.
pub fn keep_windows_path_destination(
    context: &mut DestinationCompileContext,
    decoded: &str,
    authored: &str,
) {
    let url = destination_url(decoded, authored);
    if let Some(node) = context.stack.last_mut().and_then(Value::as_object_mut) {
        node.insert("url".to_string(), Value::String(url));
    }
}

/// `UNFINISHED_DRIVE_PATH`: `/(?:^|\W)[A-Za-z]:(?:[\\/]\S*)?$/`.
fn unfinished_drive_path(text: &str) -> bool {
    let characters: Vec<char> = text.chars().collect();
    for start in 0..characters.len() {
        let boundary = start == 0 || !is_word_character(characters[start - 1]);
        if !boundary {
            continue;
        }
        let Some(letter) = characters.get(start) else {
            continue;
        };
        if !letter.is_ascii_alphabetic() || characters.get(start + 1) != Some(&':') {
            continue;
        }
        let after_colon = start + 2;
        if after_colon == characters.len() {
            return true;
        }
        if matches!(characters.get(after_colon), Some('/' | '\\'))
            && characters[after_colon + 1..]
                .iter()
                .all(|character| !is_js_space(*character))
        {
            return true;
        }
    }
    false
}

/// `keepWindowsPathEscape`: re-escapes the escape character when the word ending before it is an
/// unfinished drive path.
pub fn keep_windows_path_escape(context: &mut EscapeCompileContext) {
    let depth = context.stack.len();
    let Some(text) = context
        .stack
        .last_mut()
        .and_then(|node| node.get_mut("children"))
        .and_then(Value::as_array_mut)
        .and_then(|children| children.last_mut())
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    if text.get("type").and_then(Value::as_str) != Some("text") {
        return;
    }
    let Some(Value::String(value)) = text.get_mut("value") else {
        return;
    };
    let scan = context.word_scans.entry(depth).or_insert((0, 0));
    let characters: Vec<char> = value.chars().collect();
    let mut position = scan.0.min(characters.len());
    while position < characters.len() {
        if is_js_space(characters[position]) {
            scan.1 = position + 1;
        }
        position += 1;
    }
    if characters.is_empty() {
        scan.0 = 0;
        return;
    }
    let end = characters.len() - 1;
    let word_start = scan.1.min(end);
    let candidate: String = characters[word_start..end].iter().collect();
    if unfinished_drive_path(&candidate) {
        let mut updated: String = characters[..end].iter().collect();
        updated.push('\\');
        updated.push(characters[end]);
        *value = updated;
        scan.0 = characters.len() + 1;
    } else {
        scan.0 = characters.len();
    }
}

/// `keepWindowsProsePathEscape`: destinations, titles and labels are buffered in a fragment.
pub fn keep_windows_prose_path_escape(context: &mut EscapeCompileContext) {
    let node_type = context
        .stack
        .last()
        .and_then(|node| node.get("type"))
        .and_then(Value::as_str);
    if node_type != Some("fragment") {
        keep_windows_path_escape(context);
    }
}

/// `remarkKeepWindowsProsePaths`: registers the fragment-aware character escape handler.
pub fn remark_keep_windows_prose_paths(processor: &mut Processor) {
    processor
        .data()
        .from_markdown_extensions
        .push(FromMarkdownExtension {
            exit: ExitHandlers {
                character_escape: Some(CharacterEscapeHandler::KeepWindowsProsePathEscape),
                resource_destination_string: None,
                definition_destination_string: None,
            },
        });
}

/// `remarkKeepWindowsPaths`: registers destination and character escape handlers.
pub fn remark_keep_windows_paths(processor: &mut Processor) {
    processor
        .data()
        .from_markdown_extensions
        .push(FromMarkdownExtension {
            exit: ExitHandlers {
                character_escape: Some(CharacterEscapeHandler::KeepWindowsPathEscape),
                resource_destination_string: Some(DestinationHandler::KeepWindowsPathDestination),
                definition_destination_string: Some(DestinationHandler::KeepWindowsPathDestination),
            },
        });
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn destination_context(node_type: &str) -> DestinationCompileContext {
        DestinationCompileContext {
            stack: vec![json!({"type": node_type})],
        }
    }

    fn text_context(node_type: &str, value: &str) -> EscapeCompileContext {
        EscapeCompileContext {
            stack: vec![json!({
                "type": node_type,
                "children": [{"type": "text", "value": value}]
            })],
            word_scans: HashMap::new(),
        }
    }

    fn text_value(context: &EscapeCompileContext) -> String {
        context.stack[0]["children"][0]["value"]
            .as_str()
            .expect("text value")
            .to_string()
    }

    fn set_text_value(context: &mut EscapeCompileContext, value: String) {
        context.stack[0]["children"][0]["value"] = Value::String(value);
    }

    #[test]
    fn preserves_separators_and_decodes_references_once_in_destinations() {
        let cases = [
            (r"C:\R&D folder\.t3\shot.png", r"C:\R&D folder\.t3\shot.png"),
            (
                r"C:\R&amp;D folder\.t3\shot.png",
                r"C:\R&D folder\.t3\shot.png",
            ),
            (
                r"C:\work\&stuff\.t3\shot.png",
                r"C:\work\&stuff\.t3\shot.png",
            ),
            (
                r"C:\work\&amp;lt;\.t3\shot.png",
                r"C:\work\&lt;\.t3\shot.png",
            ),
        ];
        for (authored, expected) in cases {
            for node_type in ["link", "image", "definition"] {
                let mut context = destination_context(node_type);
                keep_windows_path_destination(&mut context, "decoded-fallback", authored);
                assert_eq!(context.stack[0]["url"], json!(expected), "{authored}");
            }
        }
        // A non-Windows destination keeps the parser's decoded value untouched.
        let mut context = destination_context("link");
        keep_windows_path_destination(
            &mut context,
            "https://example.com/a",
            "https://example.com/a",
        );
        assert_eq!(context.stack[0]["url"], json!("https://example.com/a"));
    }

    #[test]
    fn preserves_prose_paths_and_ordinary_escapes_across_whitespace_boundaries() {
        for whitespace in [" ", "\t", "\u{00a0}", "\u{2003}", "\u{202f}", "\u{feff}"] {
            for node_type in ["paragraph", "fragment"] {
                for prose in [false, true] {
                    if prose && node_type == "fragment" {
                        continue;
                    }
                    let mut context =
                        text_context(node_type, &format!("Before{whitespace}C:\\Users\\me_"));
                    if prose {
                        keep_windows_prose_path_escape(&mut context);
                    } else {
                        keep_windows_path_escape(&mut context);
                    }
                    let current = text_value(&context);
                    set_text_value(&mut context, format!("{current}build"));
                    let current = text_value(&context);
                    set_text_value(&mut context, format!("{current}{whitespace}*"));
                    if prose {
                        keep_windows_prose_path_escape(&mut context);
                    } else {
                        keep_windows_path_escape(&mut context);
                    }
                    let current = text_value(&context);
                    set_text_value(&mut context, format!("{current}literal*"));
                    if prose {
                        keep_windows_prose_path_escape(&mut context);
                    } else {
                        keep_windows_path_escape(&mut context);
                    }
                    assert_eq!(
                        text_value(&context),
                        format!("Before{whitespace}C:\\Users\\me\\_build{whitespace}*literal*"),
                        "ws={whitespace:?} node={node_type} prose={prose}"
                    );
                }
            }
        }
        // The prose hook does nothing inside a fragment (destinations/titles/labels).
        let mut fragment = text_context("fragment", "C:\\a_");
        keep_windows_prose_path_escape(&mut fragment);
        assert_eq!(text_value(&fragment), "C:\\a_");
    }

    #[test]
    fn plugins_register_their_from_markdown_exit_handlers() {
        let mut prose = Processor::new();
        remark_keep_windows_prose_paths(&mut prose);
        let extensions = &prose.data().from_markdown_extensions;
        assert_eq!(extensions.len(), 1);
        assert_eq!(
            extensions[0].exit.character_escape,
            Some(CharacterEscapeHandler::KeepWindowsProsePathEscape)
        );
        assert_eq!(extensions[0].exit.resource_destination_string, None);
        assert_eq!(extensions[0].exit.definition_destination_string, None);

        let mut paths = Processor::new();
        remark_keep_windows_paths(&mut paths);
        remark_keep_windows_paths(&mut paths);
        let extensions = &paths.data().from_markdown_extensions;
        assert_eq!(extensions.len(), 2);
        for extension in extensions {
            assert_eq!(
                extension.exit.character_escape,
                Some(CharacterEscapeHandler::KeepWindowsPathEscape)
            );
            assert_eq!(
                extension.exit.resource_destination_string,
                Some(DestinationHandler::KeepWindowsPathDestination)
            );
            assert_eq!(
                extension.exit.definition_destination_string,
                Some(DestinationHandler::KeepWindowsPathDestination)
            );
        }
    }

    #[test]
    fn escape_word_boundaries_and_helpers() {
        let mut context = text_context("paragraph", "one_");
        keep_windows_path_escape(&mut context);
        assert_eq!(text_value(&context), "one_");
        set_text_value(&mut context, "one_two C:\\a_".to_string());
        keep_windows_path_escape(&mut context);
        assert_eq!(text_value(&context), "one_two C:\\a\\_");

        assert!(unfinished_drive_path(" D:\\c"));
        assert!(unfinished_drive_path("D:\\c\\d"));
        assert!(unfinished_drive_path("D:"));
        assert!(!unfinished_drive_path("DD:"));
        assert!(!unfinished_drive_path("D"));
        assert!(!unfinished_drive_path("D:\\a b"));
        assert_eq!(decode_string(r"a\\b\*c&amp;d"), "a\\b*c&d");
        assert_eq!(WHITESPACE, r"\s");
    }
}
