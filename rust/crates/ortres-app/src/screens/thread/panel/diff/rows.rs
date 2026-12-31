//! The rows of a diff as they stand under each other on screen.

use super::expand::may_have_rest;
use super::patch::{Document, File, LineKind};

/// Rows hold places in the document, so a diff of 50,000 lines is cheap to lay out again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// The name of a file.
    File(usize),
    /// A line over the full width.
    Line { file: usize, line: usize },
    /// Two columns: the line before and the line after.
    Pair {
        file: usize,
        old: Option<usize>,
        new: Option<usize>,
    },
    /// The lines after a file's last hunk, not shown.
    Rest(usize),
    /// Says why a file has no lines.
    NoLines(usize),
    /// What another page put under a line, by its place in the list of them.
    Note(usize),
    /// The box to write a comment in.
    Draft,
}

impl Row {
    pub fn lines(self) -> impl Iterator<Item = usize> {
        let lines = match self {
            Self::Line { line, .. } => [Some(line), None],
            Self::Pair { old, new, .. } => [old, new],
            _ => [None, None],
        };
        lines.into_iter().flatten()
    }

    pub fn file(self) -> Option<usize> {
        match self {
            Self::File(file)
            | Self::Line { file, .. }
            | Self::Pair { file, .. }
            | Self::Rest(file)
            | Self::NoLines(file) => Some(file),
            Self::Note(_) | Self::Draft => None,
        }
    }
}

/// `draft` is the file and line that a comment is being written under, and `notes` the file and
/// line of each note. `expands` says whether the lines a patch left out can be asked for.
pub fn rows(
    document: &Document,
    split: bool,
    expands: bool,
    draft: Option<(usize, usize)>,
    notes: &[Option<(usize, usize)>],
    hidden: impl Fn(&File) -> bool,
    collapsed: impl Fn(&File) -> bool,
) -> Vec<Row> {
    let mut rows = Vec::new();
    for (file, shown) in document.files.iter().enumerate() {
        if hidden(shown) {
            continue;
        }
        if !document.raw {
            rows.push(Row::File(file));
        }
        if collapsed(shown) {
            continue;
        }
        if shown.lines.is_empty() {
            rows.push(Row::NoLines(file));
            continue;
        }
        let start = rows.len();
        if split {
            pairs(file, shown, &mut rows);
        } else {
            let lines = (0..shown.lines.len()).filter(|line| !is_at_start(shown, *line));
            rows.extend(lines.map(|line| Row::Line { file, line }));
        }
        if expands && !document.raw && may_have_rest(shown) {
            rows.push(Row::Rest(file));
        }
        // Backwards, so that notes on one line stand in their order.
        for (note, place) in notes.iter().enumerate().rev() {
            if let Some((noted, line)) = *place
                && noted == file
                && let Some(at) = rows[start..]
                    .iter()
                    .position(|row| row.lines().any(|held| held == line))
            {
                rows.insert(start + at + 1, Row::Note(note));
            }
        }
        if let Some((drafted, line)) = draft
            && drafted == file
            && let Some(at) = rows[start..]
                .iter()
                .position(|row| row.lines().any(|held| held == line))
        {
            rows.insert(start + at + 1, Row::Draft);
        }
    }
    rows
}

/// A hunk that nothing was left out before needs no row of its own.
fn is_at_start(file: &File, line: usize) -> bool {
    file.lines
        .get(line)
        .is_some_and(|held| held.kind == LineKind::Hunk)
        && Document::left_out(file, line) == 0
}

/// Puts each run of removed lines beside the added lines that follow it.
fn pairs(file: usize, shown: &File, rows: &mut Vec<Row>) {
    let kind = |line: usize| shown.lines.get(line).map(|line| line.kind);
    let run = |from: usize, wanted: LineKind| {
        (from..)
            .take_while(|line| kind(*line) == Some(wanted))
            .count()
    };
    let mut line = 0;
    while let Some(here) = kind(line) {
        match here {
            LineKind::Added | LineKind::Removed => {
                let removed = run(line, LineKind::Removed);
                let added = run(line + removed, LineKind::Added);
                for index in 0..removed.max(added) {
                    rows.push(Row::Pair {
                        file,
                        old: (index < removed).then_some(line + index),
                        new: (index < added).then_some(line + removed + index),
                    });
                }
                line += removed + added;
            }
            LineKind::Context => {
                rows.push(Row::Pair {
                    file,
                    old: Some(line),
                    new: Some(line),
                });
                line += 1;
            }
            LineKind::Hunk | LineKind::Note => {
                if !is_at_start(shown, line) {
                    rows.push(Row::Line { file, line });
                }
                line += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::super::patch::tests::{edit, section};
    use super::*;

    fn read(patch: &str) -> Document {
        Document::read(vec![section(patch)])
    }

    fn all(document: &Document, split: bool) -> Vec<Row> {
        rows(document, split, false, None, &[], |_| false, |_| false)
    }

    #[test]
    fn puts_removed_lines_beside_added_ones() {
        let document = read(
            "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1,3 +1,2 @@\n one\n-two\n-three\n+four\n",
        );
        let pair = |old, new| Row::Pair { file: 0, old, new };
        assert_eq!(
            all(&document, true),
            [
                Row::File(0),
                pair(Some(1), Some(1)),
                pair(Some(2), Some(4)),
                pair(Some(3), None),
            ]
        );
        assert_eq!(all(&document, false).len(), 5);
    }

    #[test]
    fn folded_and_hidden_files_keep_out_of_the_way() {
        let document = read(&(edit("a.rs", "x") + &edit("b.rs", "x") + &edit("c.rs", "x")));
        let shown = rows(
            &document,
            false,
            false,
            None,
            &[],
            |file| file.path == "a.rs",
            |file| file.path == "b.rs",
        );
        assert_eq!(shown[..2], [Row::File(1), Row::File(2)]);
        assert_eq!(shown.len(), 5);
    }

    #[test]
    fn a_comment_is_written_under_its_line() {
        let document = read(&edit("a.rs", "x"));
        for split in [false, true] {
            let noted = [Some((0, 3))];
            let rows = rows(
                &document,
                split,
                false,
                Some((0, 3)),
                &noted,
                |_| false,
                |_| false,
            );
            assert_eq!(
                rows[rows.len() - 2..],
                [Row::Draft, Row::Note(0)],
                "{split}"
            );
        }
    }

    #[test]
    fn a_file_without_lines_says_so() {
        let document = read("diff --git a/5.sh b/5.sh\nold mode 100644\nnew mode 100755\n");
        assert_eq!(all(&document, false), [Row::File(0), Row::NoLines(0)]);
    }
}
