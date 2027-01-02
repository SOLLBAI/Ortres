//! What the formatting buttons of the comment box do to the text that is selected.

use std::ops::Range;

use gpui_kit::assets::IconName as AssetIcon;

use super::strings as copy;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Heading,
    Bold,
    Italic,
    Code,
    List,
    TaskList,
    Mention,
}

/// `text` takes the place of `range`, and then `selection` is selected.
#[derive(Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
    pub selection: Range<usize>,
}

impl Mark {
    pub const ALL: [(Self, AssetIcon, &'static str); 7] = [
        (Self::Heading, AssetIcon::Heading, copy::HEADING),
        (Self::Bold, AssetIcon::Bold, copy::BOLD),
        (Self::Italic, AssetIcon::Italic, copy::ITALIC),
        (Self::Code, AssetIcon::Code, copy::CODE),
        (Self::List, AssetIcon::List, copy::LIST),
        (Self::TaskList, AssetIcon::ListTodo, copy::TASK_LIST),
        (Self::Mention, AssetIcon::AtSign, copy::MENTION),
    ];

    pub fn apply(self, text: &str, selected: Range<usize>) -> Edit {
        let chosen = text.get(selected.clone()).unwrap_or_default();
        match self {
            Self::Heading => before_lines(text, selected, "### "),
            Self::List => before_lines(text, selected, "- "),
            Self::TaskList => before_lines(text, selected, "- [ ] "),
            Self::Bold => around(chosen, selected, "**", "**"),
            Self::Italic => around(chosen, selected, "_", "_"),
            Self::Code if chosen.contains('\n') => around(chosen, selected, "```\n", "\n```"),
            Self::Code => around(chosen, selected, "`", "`"),
            Self::Mention => {
                // A name only counts as one after a space.
                let written = text.get(..selected.start).unwrap_or_default();
                let apart = written.chars().next_back().is_none_or(char::is_whitespace);
                let at = if apart { "@" } else { " @" };
                let caret = selected.start + at.len();
                Edit {
                    range: selected,
                    text: at.to_owned(),
                    selection: caret..caret,
                }
            }
        }
    }
}

fn around(chosen: &str, range: Range<usize>, open: &str, close: &str) -> Edit {
    let start = range.start + open.len();
    Edit {
        range,
        text: format!("{open}{chosen}{close}"),
        selection: start..start + chosen.len(),
    }
}

fn before_lines(text: &str, selected: Range<usize>, prefix: &str) -> Edit {
    let written = text.get(..selected.start).unwrap_or_default();
    let start = written.rfind('\n').map_or(0, |at| at + 1);
    let lines = text.get(start..selected.end).unwrap_or_default();
    let lines: Vec<_> = lines
        .split('\n')
        .map(|line| format!("{prefix}{line}"))
        .collect();
    let text = lines.join("\n");
    let end = start + text.len();
    Edit {
        range: start..selected.end,
        selection: if selected.is_empty() { end } else { start }..end,
        text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked(mark: Mark, text: &str, selected: Range<usize>) -> (String, String) {
        let edit = mark.apply(text, selected);
        let mut text = text.to_owned();
        text.replace_range(edit.range, &edit.text);
        let chosen = text[edit.selection].to_owned();
        (text, chosen)
    }

    #[test]
    fn a_mark_goes_around_the_words_and_keeps_them_selected() {
        let said = |text: &str, chosen: &str| (text.to_owned(), chosen.to_owned());
        assert_eq!(
            marked(Mark::Bold, "so đẹp now", 3..8),
            said("so **đẹp** now", "đẹp")
        );
        assert_eq!(marked(Mark::Code, "", 0..0), said("``", ""));
        assert_eq!(
            marked(Mark::Code, "a\nb", 0..3),
            said("```\na\nb\n```", "a\nb")
        );
    }

    #[test]
    fn a_list_takes_whole_lines() {
        assert_eq!(
            marked(Mark::TaskList, "intro\none\ntwo", 7..13).0,
            "intro\n- [ ] one\n- [ ] two"
        );
        let caret = Mark::List.apply("one", 3..3).selection;
        assert_eq!(caret, 5..5);
    }

    #[test]
    fn a_mention_stands_apart_from_the_word_before() {
        assert_eq!(marked(Mark::Mention, "ask", 3..3).0, "ask @");
        assert_eq!(marked(Mark::Mention, "ask ", 4..4).0, "ask @");
    }
}
