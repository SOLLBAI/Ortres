#![allow(dead_code)]
//! Port of `packages/shared/src/markdownOrderedListNumbers.ts`.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, MutexGuard};

use serde_json::{Map, Value};

/// `MarkdownListNode` from `mdast`.
#[derive(Debug, Clone, PartialEq)]
pub struct MarkdownListNode {
    pub r#type: String,
    pub ordered: Option<bool>,
    pub start: Option<i64>,
    pub position: Option<Value>,
    pub data: Option<Value>,
    pub children: Option<Vec<MarkdownListNode>>,
}

const WRITTEN_NUMBER: &str = r"[ \t]*(\d{1,9})[.)]";

fn byte_index_for_utf16_offset(source: &str, offset: usize) -> Option<usize> {
    let mut utf16_offset = 0usize;
    for (byte_index, character) in source.char_indices() {
        if utf16_offset == offset {
            return Some(byte_index);
        }
        utf16_offset += character.len_utf16();
        if utf16_offset > offset {
            return None;
        }
    }
    if utf16_offset == offset {
        Some(source.len())
    } else {
        None
    }
}

fn written_number_at(source: &str, offset: usize) -> Option<i64> {
    let start = byte_index_for_utf16_offset(source, offset)?;
    let bytes = source.as_bytes();
    let mut position = start;
    while position < bytes.len() && (bytes[position] == b' ' || bytes[position] == b'\t') {
        position += 1;
    }
    let digits_start = position;
    while position < bytes.len() && bytes[position].is_ascii_digit() {
        position += 1;
    }
    let digit_count = position - digits_start;
    if digit_count == 0 || digit_count > 9 {
        return None;
    }
    if position >= bytes.len() || !matches!(bytes[position], b'.' | b')') {
        return None;
    }
    source[digits_start..position].parse::<i64>().ok()
}

fn item_offset(item: &MarkdownListNode) -> Option<usize> {
    item.position
        .as_ref()?
        .get("start")?
        .get("offset")?
        .as_u64()
        .map(|offset| offset as usize)
}

fn set_written_value(item: &mut MarkdownListNode, value: i64) {
    let mut data = match item.data.take() {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    let mut h_properties = match data.get("hProperties") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    h_properties.insert("value".to_owned(), Value::String(value.to_string()));
    data.insert("hProperties".to_owned(), Value::Object(h_properties));
    item.data = Some(Value::Object(data));
}

/// CommonMark numbers an ordered list from its first marker only. An item whose written
/// number breaks the sequence keeps it.
pub fn keep_ordered_list_numbers(node: &mut MarkdownListNode, source: &str) {
    if node.children.is_none() {
        return;
    }
    if node.r#type == "list" && node.ordered == Some(true) {
        let mut expected = node.start.unwrap_or(1);
        if let Some(children) = node.children.as_mut() {
            for item in children.iter_mut() {
                let value = item_offset(item)
                    .and_then(|offset| written_number_at(source, offset))
                    .unwrap_or(expected);
                if value != expected {
                    set_written_value(item, value);
                }
                expected = value + 1;
            }
        }
    }
    if let Some(children) = node.children.as_mut() {
        for child in children.iter_mut() {
            keep_ordered_list_numbers(child, source);
        }
    }
}

static ENABLED_PROCESSORS: LazyLock<Mutex<HashSet<usize>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn enabled_processors() -> MutexGuard<'static, HashSet<usize>> {
    ENABLED_PROCESSORS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn processor_key<T>(processor: &T) -> usize {
    processor as *const T as usize
}

/// Opts a processor in; user messages show the numbers the composer showed.
pub fn remark_enable_ordered_list_numbers<T>(processor: &T) {
    enabled_processors().insert(processor_key(processor));
}

pub fn keeps_ordered_list_numbers<T>(processor: &T) -> bool {
    enabled_processors().contains(&processor_key(processor))
}

/// Sits before list recovery so offsets still point into the file.
pub fn remark_keep_ordered_list_numbers<T>(processor: &T) -> impl Fn(&mut MarkdownListNode, &str) {
    let key = processor_key(processor);
    move |tree, source| {
        if enabled_processors().contains(&key) {
            keep_ordered_list_numbers(tree, source);
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(
        node_type: &str,
        ordered: Option<bool>,
        start: Option<i64>,
        offset: Option<u64>,
        children: Option<Vec<MarkdownListNode>>,
    ) -> MarkdownListNode {
        MarkdownListNode {
            r#type: node_type.to_owned(),
            ordered,
            start,
            position: offset.map(|offset| json!({"start": {"offset": offset}})),
            data: None,
            children,
        }
    }

    fn item(offset: Option<u64>) -> MarkdownListNode {
        node("listItem", None, None, offset, Some(Vec::new()))
    }

    fn value_of(list_item: &MarkdownListNode) -> Option<&str> {
        list_item
            .data
            .as_ref()?
            .get("hProperties")?
            .get("value")?
            .as_str()
    }

    #[test]
    fn leaves_nodes_without_children_untouched() {
        let mut leaf = node("paragraph", None, None, Some(0), None);
        keep_ordered_list_numbers(&mut leaf, "3. answer");
        assert_eq!(leaf, node("paragraph", None, None, Some(0), None));
    }

    #[test]
    fn keeps_written_numbers_that_break_the_sequence() {
        let source = "3. first\n5. second\n6. third";
        let mut list = node(
            "list",
            Some(true),
            None,
            None,
            Some(vec![item(Some(0)), item(Some(9)), item(Some(19))]),
        );
        keep_ordered_list_numbers(&mut list, source);
        let items = list.children.as_ref().expect("children");
        assert_eq!(value_of(&items[0]), Some("3"));
        assert_eq!(value_of(&items[1]), Some("5"));
        assert_eq!(value_of(&items[2]), None);
    }

    #[test]
    fn starts_from_the_list_start_and_accepts_parenthesis_markers() {
        let source = "\t5) first\n6. second";
        let mut list = node(
            "list",
            Some(true),
            Some(5),
            None,
            Some(vec![item(Some(0)), item(Some(10))]),
        );
        keep_ordered_list_numbers(&mut list, source);
        let items = list.children.as_ref().expect("children");
        assert_eq!(value_of(&items[0]), None);
        assert_eq!(value_of(&items[1]), None);
    }

    #[test]
    fn ignores_missing_offsets_or_invalid_written_numbers() {
        let source = "1234567890. x\n3. y\n9. z";
        let mut list = node(
            "list",
            Some(true),
            Some(1),
            None,
            Some(vec![
                item(None),
                item(Some(0)),
                item(Some(14)),
                item(Some(19)),
            ]),
        );
        keep_ordered_list_numbers(&mut list, source);
        let items = list.children.as_ref().expect("children");
        assert_eq!(value_of(&items[0]), None);
        assert_eq!(value_of(&items[1]), None);
        assert_eq!(value_of(&items[2]), None);
        assert_eq!(value_of(&items[3]), Some("9"));
    }

    #[test]
    fn preserves_existing_data_and_h_properties_when_overriding() {
        let source = "3. answer";
        let mut first = item(Some(0));
        first.data = Some(json!({"className": "task", "hProperties": {"id": "item-1"}}));
        let mut list = node("list", Some(true), None, None, Some(vec![first]));
        keep_ordered_list_numbers(&mut list, source);
        let data = list.children.as_ref().expect("children")[0]
            .data
            .as_ref()
            .expect("data");
        assert_eq!(data.get("className"), Some(&json!("task")));
        assert_eq!(data["hProperties"]["id"], json!("item-1"));
        assert_eq!(data["hProperties"]["value"], json!("3"));
    }

    #[test]
    fn skips_numbering_for_unordered_lists_but_recurses_into_children() {
        let source = "- outer\n3. inner";
        let inner_item = item(Some(8));
        let inner_list = node("list", Some(true), None, None, Some(vec![inner_item]));
        let mut outer = node("list", Some(false), None, None, Some(vec![inner_list]));
        keep_ordered_list_numbers(&mut outer, source);
        let inner = &outer.children.as_ref().expect("outer children")[0];
        assert_eq!(
            value_of(&inner.children.as_ref().expect("inner children")[0]),
            Some("3")
        );
    }

    #[test]
    fn processor_registration_controls_the_transformer() {
        let processor = 1_u8;
        let other = 2_u8;
        let source = "3. answer";
        let tree = || node("list", Some(true), None, None, Some(vec![item(Some(0))]));
        let disabled_transformer = remark_keep_ordered_list_numbers(&processor);
        let mut disabled_tree = tree();
        disabled_transformer(&mut disabled_tree, source);
        assert_eq!(
            value_of(&disabled_tree.children.as_ref().expect("children")[0]),
            None
        );
        assert!(!keeps_ordered_list_numbers(&processor));
        remark_enable_ordered_list_numbers(&processor);
        assert!(keeps_ordered_list_numbers(&processor));
        assert!(!keeps_ordered_list_numbers(&other));
        let transformer = remark_keep_ordered_list_numbers(&processor);
        let mut enabled_tree = tree();
        transformer(&mut enabled_tree, source);
        assert_eq!(
            value_of(&enabled_tree.children.as_ref().expect("children")[0]),
            Some("3")
        );
    }

    #[test]
    fn written_offsets_are_utf16_code_units() {
        let source = "😀 3. answer";
        let mut list = node("list", Some(true), None, None, Some(vec![item(Some(3))]));
        keep_ordered_list_numbers(&mut list, source);
        assert_eq!(
            value_of(&list.children.as_ref().expect("children")[0]),
            Some("3")
        );
    }
}
