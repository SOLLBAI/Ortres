//! Port of `packages/shared/src/markdownOrderedListNumbers.ts`. `keepOrderedListNumbers` is on for
//! a [`MarkdownProcessor`](crate::markdown_pipeline::MarkdownProcessor) whose plugins ask for it.

use serde_json::Value;

use crate::markdown_pipeline::MarkdownAstNode;
use crate::markdown_pipeline::script_punctuation::set_h_property;

/// The number of `/[ \t]*(\d{1,9})[.)]/y` at `offset`.
fn written_number_at(source: &[u16], offset: usize) -> Option<i64> {
    let is = |unit: &u16, characters: &str| {
        u8::try_from(*unit).is_ok_and(|unit| characters.as_bytes().contains(&unit))
    };
    let rest = source.get(offset..)?;
    let spaces = rest.iter().take_while(|unit| is(unit, " \t")).count();
    let digits: Vec<i64> = rest[spaces..]
        .iter()
        .take_while(|unit| is(unit, "0123456789"))
        .map(|unit| i64::from(*unit) - i64::from(b'0'))
        .collect();
    let marker = rest.get(spaces + digits.len())?;
    ((1..=9).contains(&digits.len()) && is(marker, ".)"))
        .then(|| digits.iter().fold(0, |number, digit| number * 10 + digit))
}

/// CommonMark numbers an ordered list from its first marker only. An item whose written
/// number breaks the sequence keeps it.
pub fn keep_ordered_list_numbers(node: &mut MarkdownAstNode, source: &[u16]) {
    let is_ordered = node.rest.get("ordered") == Some(&Value::Bool(true));
    if node.node_type == "list" && is_ordered {
        let mut expected = node.rest.get("start").and_then(Value::as_i64).unwrap_or(1);
        for item in node.children.iter_mut().flatten() {
            let offset = item
                .position
                .as_ref()
                .and_then(|position| position.start.offset);
            let value = offset
                .and_then(|offset| written_number_at(source, offset))
                .unwrap_or(expected);
            if value != expected {
                set_h_property(item, "value", value.to_string());
            }
            expected = value + 1;
        }
    }
    for child in node.children.iter_mut().flatten() {
        keep_ordered_list_numbers(child, source);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn item(offset: Option<usize>) -> Value {
        let mut item = json!({ "type": "listItem", "children": [] });
        if let Some(offset) = offset {
            let point = json!({ "line": 1, "column": 1, "offset": offset });
            item["position"] = json!({ "start": point, "end": point });
        }
        item
    }

    fn list(start: Option<i64>, items: Vec<Value>) -> Value {
        json!({ "type": "list", "ordered": true, "start": start, "children": items })
    }

    fn kept(tree: Value, source: &str) -> Value {
        let mut tree: MarkdownAstNode = serde_json::from_value(tree).unwrap();
        let source: Vec<u16> = source.encode_utf16().collect();
        keep_ordered_list_numbers(&mut tree, &source);
        serde_json::to_value(tree).unwrap()
    }

    fn values(tree: &Value) -> Vec<Option<&str>> {
        let items = tree["children"].as_array().unwrap();
        items
            .iter()
            .map(|item| item["data"]["hProperties"]["value"].as_str())
            .collect()
    }

    #[test]
    fn keeps_written_numbers_that_break_the_sequence() {
        let items = vec![item(Some(0)), item(Some(9)), item(Some(19))];
        let tree = kept(list(None, items), "3. first\n5. second\n6. third");
        assert_eq!(values(&tree), [Some("3"), Some("5"), None]);
    }

    #[test]
    fn starts_from_the_list_start_and_accepts_parenthesis_markers() {
        let tree = kept(
            list(Some(5), vec![item(Some(0)), item(Some(10))]),
            "\t5) first\n6. second",
        );
        assert_eq!(values(&tree), [None, None]);
    }

    #[test]
    fn ignores_missing_offsets_and_numbers_that_are_too_long() {
        let items = [None, Some(0), Some(14), Some(19), Some(90)].map(item);
        let tree = kept(list(Some(1), items.into()), "1234567890. x\n3. y\n9. z");
        assert_eq!(values(&tree), [None, None, None, Some("9"), None]);
    }

    #[test]
    fn preserves_existing_data_and_h_properties() {
        let mut first = item(Some(0));
        first["data"] = json!({ "className": "task", "hProperties": { "id": "item-1" } });
        let tree = kept(list(None, vec![first]), "3. answer");
        assert_eq!(
            tree["children"][0]["data"],
            json!({ "className": "task", "hProperties": { "id": "item-1", "value": "3" } })
        );
    }

    #[test]
    fn reads_ordered_lists_inside_others_and_counts_utf16_units() {
        let inner = list(None, vec![item(Some(3))]);
        let outer = json!({ "type": "list", "ordered": false, "children": [inner] });
        let tree = kept(outer, "😀 3. answer");
        assert_eq!(values(&tree["children"][0]), [Some("3")]);
        assert_eq!(tree["children"][0].get("data"), None);
    }
}
