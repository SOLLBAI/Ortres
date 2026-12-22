#![allow(dead_code)]

//! `readableSearchText` from `apps/server/src/orchestration-v2/messageSearchIndex.ts`.

use ortres_shared::assistant_citations::assistant_citations_to_plain_text;
use ortres_shared::js_text::is_js_space;

/// `/(!?\[)([^\]\n]*)(\]\([^)\s]*\))/g`, unescaping `\*` and `\_` in each label.
fn read_link_labels(text: &str) -> String {
    let mut readable = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let (before, after_open) = rest.split_at(open + 1);
        readable.push_str(before);
        rest = after_open;
        let Some(end) = rest.find([']', '\n']) else {
            continue;
        };
        let (label, close) = rest.split_at(end);
        let Some(target) = close.strip_prefix("](") else {
            continue;
        };
        let Some(stop) = target.find(|c: char| c == ')' || is_js_space(c)) else {
            continue;
        };
        if !target[stop..].starts_with(')') {
            continue;
        }
        let (link, after_link) = close.split_at("](".len() + stop + 1);
        readable.push_str(&label.replace("\\*", "*").replace("\\_", "_"));
        readable.push_str(link);
        rest = after_link;
    }
    readable.push_str(rest);
    readable
}

/// What `search_text` holds for a message: its text as it reads. `None` when that is the stored
/// text, so most messages store nothing extra.
pub fn readable_search_text(text: &str) -> Option<String> {
    let readable = read_link_labels(&assistant_citations_to_plain_text(text));
    (readable != text).then_some(readable)
}

#[cfg(test)]
mod tests {
    use super::readable_search_text;

    fn readable(text: &str) -> Option<String> {
        readable_search_text(text)
    }

    #[test]
    fn reads_link_labels_as_written() {
        assert_eq!(
            readable(r"see [\_\_init\_\_.py](src/__init__.py) and ![a\*b](x)"),
            Some("see [__init__.py](src/__init__.py) and ![a*b](x)".to_owned())
        );
        // The first `[` of a run opens the label, so a nested one is part of it.
        assert_eq!(readable(r"[\_[\_x](y)"), Some("[_[_x](y)".to_owned()));
        for unchanged in [
            "plain",
            r"[\_x] (y)",
            r"[\_x](a b)",
            r"[\_x](a",
            "[\\_\n](a)",
            r"\_x",
            r"[\~x](y)",
            r"[a](x[\_b](c)",
        ] {
            assert_eq!(readable(unchanged), None, "{unchanged}");
        }
        assert_eq!(
            readable(r"[a](b c) [\_d](e)"),
            Some("[a](b c) [_d](e)".to_owned())
        );
    }
}
