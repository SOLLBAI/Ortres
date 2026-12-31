//! A comment on lines of a diff or a file, as the web app hands it to the agent
//! (`apps/web/src/reviewCommentContext.ts`).

use super::patch::{Document, File, Line, LineKind};

/// What a reader wrote about some lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub path: String,
    /// The first and last line, counted from 0 inside the shown file.
    pub start: usize,
    pub end: usize,
    /// How the lines are named, such as `+12` or `12 to 15`.
    pub range: String,
    pub text: String,
    /// The lines themselves.
    pub excerpt: String,
    /// `diff`, or the language of the file.
    pub fence: String,
}

fn marker(kind: LineKind) -> &'static str {
    match kind {
        LineKind::Added => "+",
        LineKind::Removed => "-",
        _ => " ",
    }
}

fn is_code(line: &Line) -> bool {
    !matches!(line.kind, LineKind::Hunk | LineKind::Note)
}

/// `buildDiffReviewComment`: a comment on the lines from `first` to `last` of `file`.
pub fn on_diff(
    document: &Document,
    file: &File,
    first: usize,
    last: usize,
    text: &str,
) -> Option<Comment> {
    let (first, last) = (first.min(last), first.max(last));
    let lines: Vec<&Line> = file
        .lines
        .get(first..=last)?
        .iter()
        .filter(|line| is_code(line))
        .collect();
    let range = |number: fn(&Line) -> u32| {
        let mut numbered = lines.iter().map(|line| number(line)).filter(|it| *it > 0);
        let start = numbered.next();
        (
            start.unwrap_or(0),
            numbered.count() + usize::from(start.is_some()),
        )
    };
    let (old, new) = (range(|line| line.old), range(|line| line.new));
    let mut excerpt = format!("@@ -{},{} +{},{} @@", old.0, old.1, new.0, new.1);
    for line in &lines {
        excerpt.push('\n');
        excerpt.push_str(marker(line.kind));
        excerpt.push_str(document.text(file, line));
    }
    // Hunk headers are no lines of the file, so the web app does not count them.
    let position = |index: usize| {
        file.lines[..index]
            .iter()
            .filter(|line| is_code(line))
            .count()
    };
    Some(Comment {
        path: file.path.clone(),
        start: position(first),
        end: position(last),
        range: range_label(&lines)?,
        text: text.trim().to_owned(),
        excerpt,
        fence: "diff".to_owned(),
    })
}

/// `formatDiffReviewRangeLabel`
fn range_label(lines: &[&Line]) -> Option<String> {
    let (first, last) = (lines.first()?, lines.last()?);
    let number = |line: &Line| if line.new > 0 { line.new } else { line.old };
    let sign = marker(first.kind).trim();
    let sign = if lines.iter().all(|line| line.kind == first.kind) {
        sign
    } else {
        ""
    };
    let (from, to) = (number(first), number(last));
    Some(if from == to {
        format!("{sign}{from}")
    } else {
        format!("{sign}{from} to {sign}{to}")
    })
}

fn attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The text that the server and every client read back as a review comment.
pub fn to_message(comment: &Comment, section_id: &str, section_title: &str) -> String {
    let longest = comment
        .excerpt
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!(
        "<review_comment sectionId=\"{}\" sectionTitle=\"{}\" filePath=\"{}\" startIndex=\"{}\" \
         endIndex=\"{}\" rangeLabel=\"{}\">\n{}\n{fence}{}\n{}\n{fence}\n</review_comment>\n",
        attribute(section_id),
        attribute(section_title),
        attribute(&comment.path),
        comment.start,
        comment.end,
        attribute(&comment.range),
        comment.text,
        comment.fence,
        comment.excerpt,
    )
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::super::patch::tests::{edit, section};
    use super::*;

    fn document() -> Document {
        Document::read(vec![section(&edit("a.rs", "new"))])
    }

    #[test]
    fn names_the_lines_it_is_about() {
        let document = document();
        let file = &document.files[0];
        let range = |first, last| {
            on_diff(&document, file, first, last, "x")
                .map(|comment| (comment.range, comment.start, comment.end))
        };
        // Line 0 is the hunk header, then ` same`, `-old`, `+new`.
        assert_eq!(range(3, 3), Some(("+2".into(), 2, 2)));
        assert_eq!(range(2, 2), Some(("-2".into(), 1, 1)));
        assert_eq!(range(3, 1), Some(("1 to 2".into(), 0, 2)));
        assert_eq!(range(0, 0), None);
        assert_eq!(range(3, 9), None);
    }

    #[test]
    fn writes_what_the_web_app_reads_back() {
        let document = document();
        let comment = on_diff(&document, &document.files[0], 2, 3, "  Why? ").unwrap();
        assert_eq!(
            to_message(&comment, "turn:r", "Turn \"1\""),
            "<review_comment sectionId=\"turn:r\" sectionTitle=\"Turn &quot;1&quot;\" \
             filePath=\"a.rs\" startIndex=\"1\" endIndex=\"2\" rangeLabel=\"2\">\n\
             Why?\n```diff\n@@ -2,1 +2,1 @@\n-old\n+new\n```\n</review_comment>\n"
        );
    }

    #[test]
    fn a_fence_is_longer_than_any_in_the_code() {
        let mut comment = on_diff(&document(), &document().files[0], 3, 3, "x").unwrap();
        comment.excerpt = "+````md".into();
        assert!(to_message(&comment, "a", "b").contains("\n`````diff\n+````md\n`````\n"));
    }
}
