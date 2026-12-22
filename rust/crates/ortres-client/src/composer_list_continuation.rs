//! Markdown list editing in the message box, from `apps/web/src/composer-list-continuation.ts`.
//! Offsets are UTF-8 byte offsets. The web editor's chips are plain text here, so nothing guards
//! the inside of one.

use ortres_shared::js_text::{is_js_space, js_trim};

/// `Number.MAX_SAFE_INTEGER`
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerListEdit {
    pub start: usize,
    pub end: usize,
    pub replacement: String,
    /// `cursorAfter`: the caret once the edit is applied.
    pub cursor_after: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MarkerKind<'a> {
    Ordered { number: &'a str, delimiter: char },
    Task,
    Bullet(char),
}

#[derive(Debug, Clone, Copy)]
struct ListMarker<'a> {
    kind: MarkerKind<'a>,
    indent: &'a str,
    space: &'a str,
    /// `markerEnd`
    end: usize,
    /// Column a nested item must reach to belong to this item.
    content_column: usize,
}

/// `((?:[ \t]+)|\s*$)`
fn padding(rest: &str) -> Option<&str> {
    let blank = &rest[..rest.len() - rest.trim_start_matches([' ', '\t']).len()];
    if !blank.is_empty() {
        Some(blank)
    } else if rest.chars().all(is_js_space) {
        Some(rest)
    } else {
        None
    }
}

fn parse_list_marker(line: &str) -> Option<ListMarker<'_>> {
    let rest = line.trim_start_matches([' ', '\t']);
    let indent = &line[..line.len() - rest.len()];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (first, after) = {
        let mut chars = rest[digits..].chars();
        (chars.next()?, chars.as_str())
    };
    if digits > 0 {
        if !matches!(first, '.' | ')') {
            return None;
        }
        let space = padding(after)?;
        return Some(ListMarker {
            kind: MarkerKind::Ordered {
                number: &rest[..digits],
                delimiter: first,
            },
            indent,
            space,
            end: indent.len() + digits + 1 + space.len(),
            content_column: content_column(indent, digits + 1, space),
        });
    }
    if first == '-'
        && let Some(gap) = after.chars().next().filter(|ch| is_js_space(*ch))
        && let Some(checked) = after[gap.len_utf8()..].strip_prefix('[')
        && let Some(after_box) = checked
            .strip_prefix([' ', 'x', 'X'])
            .and_then(|rest| rest.strip_prefix(']'))
        && let Some(space) = padding(after_box)
    {
        // The checkbox is item content, so a task's content starts after "- ".
        return Some(ListMarker {
            kind: MarkerKind::Task,
            indent,
            space,
            end: line.len() - after_box.len() + space.len(),
            content_column: content_column(indent, 1, &after[..gap.len_utf8()]),
        });
    }
    if !matches!(first, '-' | '*' | '+') {
        return None;
    }
    let space = padding(after)?;
    Some(ListMarker {
        kind: MarkerKind::Bullet(first),
        indent,
        space,
        end: indent.len() + 1 + space.len(),
        content_column: content_column(indent, 1, space),
    })
}

/// CommonMark content follows 1-4 columns of padding; wider padding is code, so the content
/// column sits one column past the marker.
fn content_column(indent: &str, marker_width: usize, padding: &str) -> usize {
    let marker_end = indent_width(indent, 0) + marker_width;
    let space = indent_width(padding, marker_end);
    marker_end + if (1..=4).contains(&space) { space } else { 1 }
}

/// Markdown tabs advance to the next four-column stop.
fn indent_width(line: &str, from_column: usize) -> usize {
    let mut column = from_column;
    for ch in line.chars() {
        match ch {
            ' ' => column += 1,
            '\t' => column += 4 - column % 4,
            _ => break,
        }
    }
    column - from_column
}

fn safe_integer(text: &str) -> Option<u64> {
    text.parse()
        .ok()
        .filter(|number| *number <= MAX_SAFE_INTEGER)
}

/// `nextOrderedMarkerText`, without the delimiter.
fn next_number(number: &str) -> String {
    match safe_integer(number) {
        Some(value) => format!("{:0>width$}", value + 1, width = number.len()),
        None => number.to_owned(),
    }
}

fn next_marker_text(marker: &ListMarker<'_>) -> String {
    let indent = marker.indent;
    match marker.kind {
        MarkerKind::Ordered { number, delimiter } => {
            format!("{indent}{}{delimiter} ", next_number(number))
        }
        MarkerKind::Task => format!("{indent}- [ ] "),
        MarkerKind::Bullet(bullet) => format!("{indent}{bullet} "),
    }
}

/// The renumbered text after `after_line_end`, and where it ends in `value`.
fn renumber_following_items(
    value: &str,
    after_line_end: usize,
    marker: &ListMarker<'_>,
) -> Option<(usize, String)> {
    let MarkerKind::Ordered { number, delimiter } = marker.kind else {
        return None;
    };
    let base_width = indent_width(marker.indent, 0);
    let mut expected = safe_integer(number)? + 2;
    let mut text = String::new();
    let mut position = after_line_end;
    let mut copied_until = after_line_end;
    while position < value.len() && expected <= MAX_SAFE_INTEGER {
        let line_start = position + 1;
        let line = value[line_start..].split('\n').next().unwrap_or_default();
        position = line_start + line.len();
        let width = indent_width(line, 0);
        if js_trim(line).is_empty() || width < base_width {
            break;
        }
        if width > base_width {
            continue;
        }
        let Some(current) = parse_list_marker(line) else {
            break;
        };
        let MarkerKind::Ordered {
            number: held,
            delimiter: held_delimiter,
        } = current.kind
        else {
            break;
        };
        if held_delimiter != delimiter {
            break;
        }
        let number_start = line_start + current.indent.len();
        let replacement = if held.starts_with('0') {
            format!("{expected:0>width$}", width = held.len())
        } else {
            expected.to_string()
        };
        if replacement != held {
            text.push_str(&value[copied_until..number_start]);
            text.push_str(&replacement);
            copied_until = number_start + held.len();
        }
        expected += 1;
    }
    (!text.is_empty()).then_some((copied_until, text))
}

/// `(start, end)` of the line around `cursor`.
fn current_line(value: &str, cursor: usize) -> (usize, usize) {
    let start = value[..cursor].rfind('\n').map_or(0, |index| index + 1);
    let end = value[cursor..]
        .find('\n')
        .map_or(value.len(), |index| cursor + index);
    (start, end)
}

fn list_markers_above(value: &str, line_start: usize) -> impl Iterator<Item = ListMarker<'_>> {
    value[..line_start]
        .strip_suffix('\n')
        .into_iter()
        .flat_map(|above| above.rsplit('\n'))
        .map_while(parse_list_marker)
}

fn parent_marker<'a>(
    value: &'a str,
    line_start: usize,
    marker: &ListMarker<'_>,
) -> Option<ListMarker<'a>> {
    let width = indent_width(marker.indent, 0);
    list_markers_above(value, line_start).find(|above| indent_width(above.indent, 0) < width)
}

/// `(replacedLength, text)`
fn nested_number(
    marker: &ListMarker<'_>,
    previous_child: Option<&ListMarker<'_>>,
) -> (usize, String) {
    let MarkerKind::Ordered { number, delimiter } = marker.kind else {
        return (0, String::new());
    };
    let text = match previous_child.map(|child| child.kind) {
        Some(MarkerKind::Ordered {
            number: previous,
            delimiter: held,
        }) if held == delimiter => next_number(previous),
        _ => "1".to_owned(),
    };
    (number.len(), text)
}

/// `listContinuationForEnter`
pub fn list_continuation_for_enter(value: &str, cursor: usize) -> Option<ComposerListEdit> {
    if !value.is_char_boundary(cursor) {
        return None;
    }
    let (line_start, line_end) = current_line(value, cursor);
    let marker = parse_list_marker(&value[line_start..line_end])?;
    let marker_end = line_start + marker.end;
    if marker.space.is_empty() || cursor < marker_end {
        return None;
    }
    if js_trim(&value[marker_end..line_end]).is_empty() {
        let parent = parent_marker(value, line_start, &marker);
        let replacement = parent.as_ref().map(next_marker_text).unwrap_or_default();
        let cursor_after = line_start + replacement.len();
        let end = cursor.max(marker_end);
        let renumbered =
            parent.and_then(|parent| renumber_following_items(value, line_end, &parent));
        return Some(match renumbered {
            Some((renumbered_end, text)) => ComposerListEdit {
                start: line_start,
                end: renumbered_end,
                replacement: replacement + &value[end..line_end] + &text,
                cursor_after,
            },
            None => ComposerListEdit {
                start: line_start,
                end,
                replacement,
                cursor_after,
            },
        });
    }
    let insertion = format!("\n{}", next_marker_text(&marker));
    let cursor_after = cursor + insertion.len();
    Some(match renumber_following_items(value, line_end, &marker) {
        Some((end, text)) => ComposerListEdit {
            start: cursor,
            end,
            replacement: insertion + &value[cursor..line_end] + &text,
            cursor_after,
        },
        None => ComposerListEdit {
            start: cursor,
            end: cursor,
            replacement: insertion,
            cursor_after,
        },
    })
}

fn caret_after(
    start: usize,
    line_start: usize,
    replaced_end: usize,
    indent_length: usize,
    replacement_length: usize,
) -> usize {
    if start < replaced_end {
        line_start + indent_length
    } else {
        start - replaced_end + line_start + replacement_length
    }
}

/// `listIndentForTab`, for a caret without a selection.
pub fn list_indent_for_tab(value: &str, cursor: usize) -> Option<ComposerListEdit> {
    if !value.is_char_boundary(cursor) {
        return None;
    }
    let (line_start, line_end) = current_line(value, cursor);
    let marker = parse_list_marker(&value[line_start..line_end])?;
    let width = indent_width(marker.indent, 0);
    let mut previous_child: Option<ListMarker<'_>> = None;
    for above in list_markers_above(value, line_start) {
        let above_width = indent_width(above.indent, 0);
        if above_width < width {
            break;
        }
        if above_width > width {
            if previous_child.is_none_or(|child| above_width < indent_width(child.indent, 0)) {
                previous_child = Some(above);
            }
            continue;
        }
        let indent = match &previous_child {
            Some(child) => child.indent.to_owned(),
            None => above.indent.to_owned() + &" ".repeat(above.content_column - above_width),
        };
        let (replaced, number) = nested_number(&marker, previous_child.as_ref());
        let replaced_end = line_start + marker.indent.len() + replaced;
        let indent_length = indent.len();
        let replacement = indent + &number;
        return Some(ComposerListEdit {
            start: line_start,
            end: replaced_end,
            cursor_after: caret_after(
                cursor,
                line_start,
                replaced_end,
                indent_length,
                replacement.len(),
            ),
            replacement,
        });
    }
    Some(ComposerListEdit {
        start: line_start,
        end: line_start,
        replacement: "  ".to_owned(),
        cursor_after: cursor + 2,
    })
}

/// `listOutdentForTab`, for a caret without a selection.
pub fn list_outdent_for_tab(value: &str, cursor: usize) -> Option<ComposerListEdit> {
    if !value.is_char_boundary(cursor) {
        return None;
    }
    let (line_start, line_end) = current_line(value, cursor);
    let marker =
        parse_list_marker(&value[line_start..line_end]).filter(|held| !held.indent.is_empty())?;
    let parent = parent_marker(value, line_start, &marker);
    // With no parent above, undo one step of Tab's two-space fallback.
    let indent = parent.map_or_else(
        || {
            ["\t", "  ", " "]
                .iter()
                .find_map(|step| marker.indent.strip_prefix(step))
                .unwrap_or(marker.indent)
        },
        |parent| parent.indent,
    );
    let continued = parent.filter(|parent| {
        matches!((parent.kind, marker.kind),
            (MarkerKind::Ordered { delimiter: held, .. }, MarkerKind::Ordered { delimiter, .. })
                if held == delimiter)
    });
    let (replaced, number) = match &continued {
        Some(parent) => nested_number(&marker, Some(parent)),
        None => (0, String::new()),
    };
    let replaced_end = line_start + marker.indent.len() + replaced;
    let replacement = format!("{indent}{number}");
    let cursor_after = caret_after(
        cursor,
        line_start,
        replaced_end,
        indent.len(),
        replacement.len(),
    );
    let renumbered =
        continued.and_then(|parent| renumber_following_items(value, line_end, &parent));
    Some(match renumbered {
        Some((end, text)) => ComposerListEdit {
            start: line_start,
            end,
            replacement: replacement + &value[replaced_end..line_end] + &text,
            cursor_after,
        },
        None => ComposerListEdit {
            start: line_start,
            end: replaced_end,
            replacement,
            cursor_after,
        },
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn apply(value: &str, edit: &ComposerListEdit) -> String {
        format!(
            "{}{}{}",
            &value[..edit.start],
            edit.replacement,
            &value[edit.end..]
        )
    }

    fn enter(value: &str, cursor: usize) -> (String, usize) {
        let edit = list_continuation_for_enter(value, cursor).unwrap();
        (apply(value, &edit), edit.cursor_after)
    }

    #[test]
    fn continues_lists_and_exits_on_an_empty_item() {
        for (value, cursor, expected) in [
            ("- foo", 5, "- foo\n- "),
            ("  * foo", 7, "  * foo\n  * "),
            ("- [x] done", 10, "- [x] done\n- [ ] "),
            ("1. foobar", 5, "1. fo\n2. obar"),
            ("1. foo\n2. ", 10, "1. foo\n"),
            ("- ", 2, ""),
            ("1)\t", 3, ""),
            ("- [ ] ", 6, ""),
            ("- việc", "- việc".len(), "- việc\n- "),
        ] {
            assert_eq!(enter(value, cursor).0, expected);
        }
        assert_eq!(list_continuation_for_enter("plain", 5), None);
        assert_eq!(list_continuation_for_enter("- foo", 1), None);
        assert_eq!(list_continuation_for_enter("1.", 2), None);
    }

    #[test]
    fn lifts_an_empty_nested_item_one_level_per_press() {
        let mut value = "1. parent\n   1. child\n      1. ".to_owned();
        for expected in [
            "1. parent\n   1. child\n   2. ",
            "1. parent\n   1. child\n2. ",
            "1. parent\n   1. child\n",
        ] {
            value = enter(&value, value.len()).0;
            assert_eq!(value, expected);
        }
        let value = "1. a\n   1. \n2. b";
        assert_eq!(
            enter(value, value.find("\n2.").unwrap()),
            ("1. a\n2. \n3. b".to_owned(), "1. a\n2. ".len())
        );
    }

    #[test]
    fn nests_under_the_parents_content_and_undoes_it() {
        for (value, expected) in [
            ("1. parent\n2. child", "1. parent\n   1. child"),
            ("10. parent\n11. child", "10. parent\n    1. child"),
            ("1.\tparent\n2. child", "1.\tparent\n    1. child"),
        ] {
            let edit = list_indent_for_tab(value, value.rfind("child").unwrap() + 2).unwrap();
            assert_eq!(apply(value, &edit), expected);
            assert_eq!(edit.cursor_after, expected.rfind("child").unwrap() + 2);
        }
        let value = "1. parent\n   1. first\n2. second";
        assert_eq!(
            apply(value, &list_indent_for_tab(value, value.len()).unwrap()),
            "1. parent\n   1. first\n   2. second"
        );
        for value in ["- parent\n- child", "1. parent\n2. child", "  7. child"] {
            let cursor = value.rfind("child").unwrap() + 2;
            let nest = list_indent_for_tab(value, cursor).unwrap();
            let nested = apply(value, &nest);
            let edit = list_outdent_for_tab(&nested, nest.cursor_after).unwrap();
            assert_eq!(apply(&nested, &edit), value);
            assert_eq!(edit.cursor_after, cursor);
        }
    }

    #[test]
    fn outdents_and_renumbers_only_within_the_parents_list() {
        for (value, expected) in [
            ("1. a\n   1. b\n2. c", "1. a\n2. b\n3. c"),
            ("- a\n  5. b", "- a\n5. b"),
        ] {
            let edit = list_outdent_for_tab(value, value.find('b').unwrap()).unwrap();
            assert_eq!(apply(value, &edit), expected);
        }
        assert_eq!(list_outdent_for_tab("- item", 6), None);
    }

    #[test]
    fn counts_like_the_web_app() {
        for (number, expected) in [
            ("1", "2"),
            ("09", "10"),
            ("001", "002"),
            ("99", "100"),
            ("99999999999999999999", "99999999999999999999"),
        ] {
            assert_eq!(next_number(number), expected);
        }
    }

    #[test]
    fn renumbers_following_items_up_to_the_list_boundary() {
        let value = "1. a go\n2. two\n03. three\n10. four";
        assert_eq!(
            enter(value, value.find("go").unwrap()),
            (
                "1. a \n2. go\n3. two\n04. three\n5. four".to_owned(),
                "1. a \n2. ".len()
            )
        );
        let value = "  1) a\n\t1) child\n  2) b\n1) parent\n  3) untouched";
        assert_eq!(
            enter(value, value.find('\n').unwrap()).0,
            "  1) a\n  2) \n\t1) child\n  3) b\n1) parent\n  3) untouched"
        );
        for boundary in ["", "text", "1) other list"] {
            let value = format!("1. a\n2. b\n{boundary}\n3. untouched");
            assert_eq!(
                enter(&value, 4).0,
                format!("1. a\n2. \n3. b\n{boundary}\n3. untouched")
            );
        }
    }
}
