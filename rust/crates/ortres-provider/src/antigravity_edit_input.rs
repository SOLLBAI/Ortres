use std::path::Path;

use serde_json::{Map, Value};

pub const PRE_EDIT_FILE_LIMIT: u64 = 1024 * 1024;

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const PASCAL_KEYS: [(&str, &str); 5] = [
    ("replacement_chunks", "ReplacementChunks"),
    ("target_content", "TargetContent"),
    ("replacement_content", "ReplacementContent"),
    ("start_line", "StartLine"),
    ("end_line", "EndLine"),
];

/// One decoded `ReplacementChunk`. `start_line` / `end_line` are the raw values
/// (`Schema.Unknown`); `None` when the key is missing.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplacementChunk {
    pub target_content: String,
    pub replacement_content: String,
    pub start_line: Option<Value>,
    pub end_line: Option<Value>,
}

/// The decoded edit input: which union member matched.
#[derive(Debug, Clone, PartialEq)]
pub enum AntigravityEditInput {
    /// `{ ReplacementChunks: NonEmptyArray<ReplacementChunk> }` (multi_replace_file_content).
    Chunks(Vec<ReplacementChunk>),
    /// One top-level chunk (replace_file_content).
    Single(ReplacementChunk),
}

fn pascal_key(key: &str) -> Option<&'static str> {
    PASCAL_KEYS
        .iter()
        .find_map(|(snake, pascal)| (*snake == key).then_some(*pascal))
}

/// `pascalKeys`.
pub fn pascal_keys(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(pascal_keys).collect()),
        Value::Object(fields) => {
            let mut result = Map::new();
            for (key, entry) in fields {
                if let Some(pascal) = pascal_key(key) {
                    // Like the runtime, a present PascalCase value wins over its snake_case alias.
                    if fields.get(pascal).is_none_or(Value::is_null) {
                        result.insert(pascal.to_owned(), pascal_keys(entry));
                    }
                } else if result.get(key).is_none_or(Value::is_null) {
                    result.insert(key.clone(), pascal_keys(entry));
                }
            }
            Value::Object(result)
        }
        _ => value.clone(),
    }
}

/// `lineOf`: a positive safe integer, else `None`.
pub fn line_of(value: Option<&Value>) -> Option<u64> {
    let number = value?.as_number()?;
    if let Some(unsigned) = number.as_u64() {
        return (1..=MAX_SAFE_INTEGER)
            .contains(&unsigned)
            .then_some(unsigned);
    }
    let float = number.as_f64()?;
    if float.is_finite() && float.fract() == 0.0 && (1.0..9_007_199_254_740_992.0).contains(&float)
    {
        Some(float as u64)
    } else {
        None
    }
}

fn decode_chunk(value: &Value) -> Option<ReplacementChunk> {
    let object = value.as_object()?;
    let target_content = object.get("TargetContent")?.as_str()?.to_owned();
    let replacement_content = object.get("ReplacementContent")?.as_str()?.to_owned();
    Some(ReplacementChunk {
        target_content,
        replacement_content,
        start_line: object.get("StartLine").cloned(),
        end_line: object.get("EndLine").cloned(),
    })
}

/// `decodeEditInput(pascalKeys(rawInput))`.
pub fn decode_edit_input(raw_input: Option<&Value>) -> Option<AntigravityEditInput> {
    let pascal = pascal_keys(raw_input?);
    if let Value::Object(object) = &pascal
        && let Some(Value::Array(items)) = object.get("ReplacementChunks")
        && !items.is_empty()
    {
        let chunks: Option<Vec<ReplacementChunk>> = items.iter().map(decode_chunk).collect();
        if let Some(chunks) = chunks {
            return Some(AntigravityEditInput::Chunks(chunks));
        }
    }
    decode_chunk(&pascal).map(AntigravityEditInput::Single)
}

/// `lineOf(decodeLocations(locations)?.[0]?.line)`: the announced line, if any.
pub fn announced_line(locations: Option<&Value>) -> Option<u64> {
    let items = locations?.as_array()?;
    if !items.iter().all(Value::is_object) {
        return None;
    }
    line_of(items.first()?.get("line"))
}

/// `readAntigravityPreEditFile`.
pub fn read_antigravity_pre_edit_file(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > PRE_EDIT_FILE_LIMIT {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn next_match(text: &str, snippet: &str, from: usize) -> Option<usize> {
    text.get(from..)
        .and_then(|rest| rest.find(snippet))
        .map(|relative| from + relative)
}

/// `uniqueStartLine`. `to: None` is `Number.POSITIVE_INFINITY`.
pub fn unique_start_line(
    text: Option<&str>,
    snippet: &str,
    from: u64,
    to: Option<u64>,
) -> Option<u64> {
    let text = text?;
    if snippet.is_empty() {
        return None;
    }
    let mut found: Option<(u64, bool)> = None;
    let mut line: u64 = 1;
    let mut line_start = 0usize;
    let mut next_break = text.find('\n');
    let mut index = next_match(text, snippet, 0);
    while let Some(current) = index {
        while let Some(break_at) = next_break {
            if break_at < current {
                line += 1;
                line_start = break_at + 1;
                next_break = next_match(text, "\n", line_start);
            } else {
                break;
            }
        }
        if to.is_some_and(|to| line > to) {
            break;
        }
        if line >= from {
            if found.is_some() {
                return None;
            }
            let end = current + snippet.len();
            let whole = current == line_start
                && (end == text.len()
                    || snippet.ends_with('\n')
                    || text.as_bytes().get(end) == Some(&b'\n'));
            found = Some((line, whole));
        }
        let step = text
            .get(current..)
            .and_then(|rest| rest.chars().next())
            .map_or(1, char::len_utf8);
        index = next_match(text, snippet, current + step);
    }
    match found {
        Some((line, true)) => Some(line),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn json_string(value: &Value) -> String {
        serde_json::to_string(value).expect("serializes")
    }

    fn chunk(target: &str, replacement: &str) -> ReplacementChunk {
        ReplacementChunk {
            target_content: target.to_owned(),
            replacement_content: replacement.to_owned(),
            start_line: None,
            end_line: None,
        }
    }

    #[test]
    fn pascal_keys_normalizes_snake_case_and_keeps_pascal_values() {
        let cases = [
            (
                json!({"target_content": "a", "TargetContent": "b"}),
                json!({"TargetContent": "b"}),
            ),
            (
                json!({"TargetContent": null, "target_content": "a"}),
                json!({"TargetContent": "a"}),
            ),
            (
                json!({"replacement_chunks": [{"start_line": 3, "x": {"end_line": 1}}], "other": 1}),
                json!({"ReplacementChunks": [{"StartLine": 3, "x": {"EndLine": 1}}], "other": 1}),
            ),
            (json!([{"end_line": 2}]), json!([{"EndLine": 2}])),
            (json!("s"), json!("s")),
            (Value::Null, Value::Null),
            (
                json!({"a": 1, "a_b": {"start_line": 1}}),
                json!({"a": 1, "a_b": {"StartLine": 1}}),
            ),
            (
                json!({"StartLine": 5, "start_line": 7}),
                json!({"StartLine": 5}),
            ),
            (
                json!({"start_line": 7, "StartLine": 5}),
                json!({"StartLine": 5}),
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(json_string(&pascal_keys(&input)), json_string(&expected));
        }
    }

    #[test]
    fn line_of_reads_positive_safe_integers() {
        assert_eq!(line_of(Some(&json!(1))), Some(1));
        assert_eq!(line_of(Some(&json!(5))), Some(5));
        assert_eq!(line_of(Some(&json!(0))), None);
        assert_eq!(line_of(Some(&json!(-1))), None);
        assert_eq!(line_of(Some(&json!(1.5))), None);
        assert_eq!(line_of(Some(&json!("5"))), None);
        assert_eq!(line_of(Some(&Value::Null)), None);
        assert_eq!(line_of(None), None);
        assert_eq!(line_of(Some(&json!(2147483648_u64))), Some(2147483648));
        assert_eq!(line_of(Some(&json!(9007199254740992_u64))), None);
    }

    #[test]
    fn decodes_single_and_chunked_edit_inputs() {
        assert_eq!(
            decode_edit_input(Some(
                &json!({"TargetContent": "a", "ReplacementContent": "b"})
            )),
            Some(AntigravityEditInput::Single(chunk("a", "b")))
        );
        assert_eq!(
            decode_edit_input(Some(&json!({
                "TargetContent": "a",
                "ReplacementContent": "b",
                "StartLine": "x",
                "Extra": 1
            }))),
            Some(AntigravityEditInput::Single(ReplacementChunk {
                target_content: "a".to_owned(),
                replacement_content: "b".to_owned(),
                start_line: Some(json!("x")),
                end_line: None,
            }))
        );
        assert_eq!(
            decode_edit_input(Some(&json!({"ReplacementChunks": []}))),
            None
        );
        assert_eq!(
            decode_edit_input(Some(&json!({
                "ReplacementChunks": [{"TargetContent": "a", "ReplacementContent": "b"}],
                "TargetContent": "c",
                "ReplacementContent": "d"
            }))),
            Some(AntigravityEditInput::Chunks(vec![chunk("a", "b")]))
        );
        assert_eq!(
            decode_edit_input(Some(&json!({
                "ReplacementChunks": [{"TargetContent": "a"}],
                "TargetContent": "c",
                "ReplacementContent": "d"
            }))),
            Some(AntigravityEditInput::Single(chunk("c", "d")))
        );
        assert_eq!(
            decode_edit_input(Some(
                &json!({"TargetContent": 1, "ReplacementContent": "b"})
            )),
            None
        );
        assert_eq!(decode_edit_input(Some(&json!({"CodeContent": "x"}))), None);
        assert_eq!(
            decode_edit_input(Some(&json!({
                "target_content": "a",
                "replacement_content": "b",
                "start_line": 5,
                "end_line": 20
            }))),
            Some(AntigravityEditInput::Single(ReplacementChunk {
                target_content: "a".to_owned(),
                replacement_content: "b".to_owned(),
                start_line: Some(json!(5)),
                end_line: Some(json!(20)),
            }))
        );
        assert_eq!(decode_edit_input(None), None);
    }

    #[test]
    fn reads_the_announced_line() {
        assert_eq!(
            announced_line(Some(&json!([{"path": "/x", "line": 5}]))),
            Some(5)
        );
        assert_eq!(announced_line(Some(&json!([{"line": 0}]))), None);
        assert_eq!(announced_line(Some(&json!([]))), None);
        assert_eq!(announced_line(Some(&json!([1]))), None);
        assert_eq!(announced_line(None), None);
    }

    #[test]
    fn finds_the_unique_whole_line_snippet() {
        let file = "alpha\nbeta\ngamma\nbeta\ndelta";
        type Case<'a> = (&'a str, &'a str, u64, Option<u64>, Option<u64>);
        let cases: [Case; 13] = [
            (file, "beta", 1, None, None),
            (file, "beta", 3, None, Some(4)),
            (file, "beta", 1, Some(3), Some(2)),
            (file, "gamma", 1, None, Some(3)),
            (file, "gamma\n", 1, None, Some(3)),
            (file, "amma", 1, None, None),
            (file, "delta", 1, None, Some(5)),
            (file, "alpha\nbeta", 1, None, Some(1)),
            (file, "", 1, None, None),
            (file, "beta\ngam", 1, None, None),
            ("aa\naa", "a", 1, None, None),
            ("xax\nb", "a", 1, None, None),
            (file, "delta", 6, None, None),
        ];
        for (text, snippet, from, to, expected) in cases {
            assert_eq!(
                unique_start_line(Some(text), snippet, from, to),
                expected,
                "text={text:?} snippet={snippet:?} from={from} to={to:?}"
            );
        }
        assert_eq!(unique_start_line(None, "x", 1, None), None);
        assert_eq!(unique_start_line(Some("b\nb"), "b", 2, Some(1)), None);
        assert_eq!(unique_start_line(Some(file), "delta", 5, Some(5)), Some(5));
    }

    #[test]
    fn reads_a_small_pre_edit_file() {
        let directory = tempfile::tempdir().unwrap();
        let small = directory.path().join("small.txt");
        std::fs::write(&small, "hello\n").unwrap();
        assert_eq!(
            read_antigravity_pre_edit_file(&small),
            Some("hello\n".to_owned())
        );
        assert_eq!(read_antigravity_pre_edit_file(directory.path()), None);
        assert_eq!(
            read_antigravity_pre_edit_file(&directory.path().join("missing.txt")),
            None
        );
        let over = directory.path().join("over.txt");
        std::fs::write(&over, vec![b'a'; PRE_EDIT_FILE_LIMIT as usize + 1]).unwrap();
        assert_eq!(read_antigravity_pre_edit_file(&over), None);
        let at_limit = directory.path().join("at-limit.txt");
        std::fs::write(&at_limit, vec![b'a'; PRE_EDIT_FILE_LIMIT as usize]).unwrap();
        let read = read_antigravity_pre_edit_file(&at_limit).expect("file at the limit is read");
        assert_eq!(read.len(), PRE_EDIT_FILE_LIMIT as usize);
    }
}
