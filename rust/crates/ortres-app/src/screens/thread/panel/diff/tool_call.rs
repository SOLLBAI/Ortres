//! The change one step of the agent recorded, as a patch the diff tab can read
//! (`apps/web/src/lib/toolCallDiff.ts`).

use std::borrow::Cow;

use serde_json::{Value, json};

use super::load::Loaded;
use super::patch::{Document, LineKind, Section};
use super::strings;

const CUT: &str = "\n… output truncated for transport";

/// A recorded text and whether the server cut it.
fn recorded(value: Option<&str>) -> (Option<&str>, bool) {
    match value.and_then(|value| value.strip_suffix(CUT)) {
        Some(value) => (Some(value), true),
        None => (value, false),
    }
}

/// Reads the answer of `orchestration.getTurnItem`; `root` is the thread's folder.
pub fn read(reply: &Value, root: Option<&str>) -> Option<Loaded> {
    let item = reply.get("item").filter(|item| item.is_object())?;
    if item["type"] != "file_change" {
        return Some(Loaded::default());
    }
    let text = |key: &str| item.get(key).and_then(Value::as_str);
    let change = item.get("changes").and_then(|changes| changes.get(0));
    let operation = change.and_then(|change| change["operation"].as_str());
    let (diff, diff_cut) = recorded(text("diffStr"));
    let empty = (diff == Some("")).then_some("");
    let (before, before_cut) =
        recorded(text("oldStr").or(empty.filter(|_| operation == Some("delete"))));
    let (after, after_cut) =
        recorded(text("newStr").or(empty.filter(|_| operation == Some("add"))));
    let patch = diff
        .filter(|diff| !diff.is_empty())
        .map(|diff| patch(item, diff))
        .map(|patch| match root {
            Some(root) => relative_headers(&patch, root),
            None => patch.into_owned(),
        });
    let mut content = Vec::new();
    if diff.is_none_or(|diff| diff.trim().is_empty()) {
        content.extend(before.map(|text| (strings::BEFORE, text.to_owned())));
        content.extend(after.map(|text| (strings::AFTER, text.to_owned())));
    }
    let mut document = Document::read(vec![Section {
        folder: String::new(),
        patch: patch.unwrap_or_default(),
    }]);
    // Text that is no patch is not shown as one when the file itself was recorded.
    if document.raw && !content.is_empty() {
        document = Document::default();
    }
    document.truncated |= diff_cut || before_cut || after_cut;
    let changes = item.get("changes").and_then(Value::as_array);
    Some(Loaded {
        document,
        content,
        recorded_files: changes.map_or(0, Vec::len),
        ..Loaded::default()
    })
}

fn slashed(path: &str) -> String {
    path.replace('\\', "/")
}

/// Whether a whole patch of an added or deleted file says what the record says.
fn agrees(patch: &str, item: &Value) -> bool {
    let document = Document::read(vec![Section {
        folder: String::new(),
        patch: patch.to_owned(),
    }]);
    let changes = item.get("changes").and_then(Value::as_array);
    !document.raw
        && !document.files.is_empty()
        && document.files.iter().all(|file| {
            let path = slashed(&file.path);
            let has = |kind| file.lines.iter().any(|line| line.kind == kind);
            !file.lines.is_empty()
                && changes.into_iter().flatten().any(|change| {
                    let held = slashed(change["path"].as_str().unwrap_or_default());
                    let fits = match change["operation"].as_str() {
                        Some("add") => !has(LineKind::Removed),
                        Some("delete") => !has(LineKind::Added),
                        _ => true,
                    };
                    fits && (held == path || held.ends_with(&format!("/{path}")))
                })
        })
}

/// Codex can record the content of an added or deleted file, or bare hunks, instead of a patch.
fn patch<'a>(item: &Value, diff: &'a str) -> Cow<'a, str> {
    let change = item.get("changes").and_then(|changes| changes.get(0));
    let operation = change.and_then(|change| change["operation"].as_str());
    let added = operation == Some("add");
    let raw = added || operation == Some("delete");
    let headed = diff.starts_with("diff --git ") || diff.starts_with("--- ");
    if headed && (!raw || agrees(diff, item)) {
        return diff.into();
    }
    let mut hunks = diff.to_owned();
    if raw {
        let ends_line = diff.ends_with('\n');
        let lines: Vec<&str> = diff
            .strip_suffix('\n')
            .unwrap_or(diff)
            .split('\n')
            .collect();
        let range = format!("1,{}", lines.len());
        let (before, after) = if added {
            ("0,0", range.as_str())
        } else {
            (range.as_str(), "0,0")
        };
        let sign = if added { '+' } else { '-' };
        let body: Vec<String> = lines.iter().map(|line| format!("{sign}{line}")).collect();
        let end = if ends_line {
            ""
        } else {
            "\\ No newline at end of file\n"
        };
        hunks = format!("@@ -{before} +{after} @@\n{}\n{end}", body.join("\n"));
    } else if !diff.trim_start().starts_with("@@ ") {
        return diff.into();
    }
    let name = item["fileName"].as_str().unwrap_or_default();
    let held = |key: &str| {
        change
            .and_then(|change| change[key].as_str())
            .unwrap_or(name)
    };
    let (old, new) = (
        format!("a/{}", held("oldPath")),
        format!("b/{}", held("path")),
    );
    let (old, new) = (json!(old).to_string(), json!(new).to_string());
    let before = if added { "/dev/null" } else { &old };
    let after = if operation == Some("delete") {
        "/dev/null"
    } else {
        &new
    };
    format!(
        "diff --git {old} {new}\n--- {before}\n+++ {after}\n{}",
        hunks.trim_start()
    )
    .into()
}

/// `name` without the folder `root`, when it is under it.
fn under<'a>(name: &'a str, root: &[&str], windows: bool) -> Option<&'a str> {
    let separator = |letter: char| letter == '/' || (windows && letter == '\\');
    let mut rest = name;
    for (at, segment) in root.iter().enumerate() {
        if at > 0 {
            let next = rest.trim_start_matches(separator);
            if next.len() == rest.len() {
                return None;
            }
            rest = next;
        }
        let head = rest.get(..segment.len())?;
        let same = if windows {
            head.eq_ignore_ascii_case(segment)
        } else {
            head == *segment
        };
        if !same {
            return None;
        }
        rest = &rest[segment.len()..];
    }
    let next = rest.trim_start_matches(separator);
    (next.len() < rest.len()).then_some(next)
}

/// Names the files of the headers from the thread's folder: Claude records them whole.
fn relative_headers(patch: &str, root: &str) -> String {
    let bytes = root.as_bytes();
    let windows = root.starts_with("\\\\")
        || (bytes.get(1) == Some(&b':') && bytes.first().is_some_and(u8::is_ascii_alphabetic));
    let separator = |letter: char| letter == '/' || (windows && letter == '\\');
    let trimmed = root.trim_end_matches(separator);
    let segments: Vec<&str> = if windows {
        trimmed
            .split(separator)
            .filter(|part| !part.is_empty())
            .collect()
    } else {
        // The empty first part keeps the leading slash.
        trimmed
            .split('/')
            .enumerate()
            .filter(|(at, part)| *at == 0 || !part.is_empty())
            .map(|(_, part)| part)
            .collect()
    };
    if segments.iter().all(|part| part.is_empty()) {
        return patch.to_owned();
    }
    let relative = |name: &str| {
        let quote = if name.starts_with('"') { "\"" } else { "" };
        let mut rest = &name[quote.len()..];
        let side = ["a/", "b/"].into_iter().find(|side| rest.starts_with(side));
        rest = &rest[side.map_or(0, str::len)..];
        match under(rest, &segments, windows) {
            Some(short) => format!("{quote}{}{short}", side.unwrap_or_default()),
            None => name.to_owned(),
        }
    };
    let mut in_header = true;
    let lines: Vec<String> = patch
        .split('\n')
        .map(|line| {
            if let Some(names) = line.strip_prefix("diff --git ") {
                in_header = true;
                let split = names.rfind(" \"b/").or_else(|| names.rfind(" b/"));
                return match split {
                    Some(at) => format!(
                        "diff --git {} {}",
                        relative(&names[..at]),
                        relative(&names[at + 1..])
                    ),
                    None => line.to_owned(),
                };
            }
            in_header &= !line.starts_with("@@");
            let named = ["--- ", "+++ "]
                .into_iter()
                .find(|head| in_header && line.starts_with(head));
            match named {
                Some(head) => format!("{head}{}", relative(&line[head.len()..])),
                None => line.to_owned(),
            }
        })
        .collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn loaded(item: Value, root: Option<&str>) -> Loaded {
        read(&json!({ "item": item }), root).unwrap()
    }

    #[test]
    fn reads_an_added_file_recorded_as_its_content() {
        let item = json!({"type": "file_change", "fileName": "/work/shop/a.rs",
            "diffStr": "one\ntwo", "changes": [{"operation": "add", "path": "/work/shop/a.rs"}]});
        let shown = loaded(item, Some("/work/shop"));
        let file = &shown.document.files[0];
        assert_eq!(
            (file.path.as_str(), file.added, file.removed),
            ("a.rs", 2, 0)
        );
    }

    #[test]
    fn names_files_from_a_windows_folder() {
        let patch = "diff --git a/C:\\Work\\shop\\b.rs b/C:\\Work\\shop\\b.rs\n\
            --- a/c:/work/shop/b.rs\n+++ b/C:\\Work\\shop\\b.rs\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(
            relative_headers(patch, "C:\\work\\shop\\"),
            "diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-a\n+b\n"
        );
        assert_eq!(
            under("/work/shopping/a", &["", "work", "shop"], false),
            None
        );
    }

    #[test]
    fn shows_the_recorded_content_without_a_diff() {
        let item = json!({"type": "file_change", "fileName": "a.rs",
            "oldStr": "a", "newStr": "b\n… output truncated for transport",
            "changes": [{"operation": "modify", "path": "a.rs"}, {"path": "b.rs"}]});
        let shown = loaded(item, None);
        assert_eq!(
            shown.content,
            [
                (strings::BEFORE, "a".to_owned()),
                (strings::AFTER, "b".to_owned())
            ]
        );
        assert!(shown.document.truncated && shown.document.files.is_empty());
        assert_eq!(shown.recorded_files, 2);
    }
}
