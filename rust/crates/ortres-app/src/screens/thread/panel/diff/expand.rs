//! Showing the unchanged lines a patch left out, from the file's contents before and after
//! (`diffFileContents.ts`).

use serde_json::{Value, json};

use super::patch::{Change, Document, File, LineKind};

/// How many lines one click shows.
pub const STEP: u32 = 100;
/// The lines of unchanged text Git puts after a change.
const CONTEXT: usize = 3;

/// The file whose contents are asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    /// [`File::key`].
    pub key: String,
    pub path: String,
    pub old_path: String,
    pub change_type: &'static str,
}

impl Wanted {
    pub fn of(file: &File) -> Self {
        Self {
            key: file.key.clone(),
            path: file.path.clone(),
            old_path: file.previous.clone().unwrap_or_else(|| file.path.clone()),
            change_type: match file.change {
                Change::Added => "new",
                Change::Deleted => "deleted",
                Change::Renamed => "rename-changed",
                Change::Modified => "change",
            },
        }
    }

    /// The fields that both `diffFileContents` methods take.
    pub fn payload(&self, mut payload: Value) -> Value {
        payload["changeType"] = json!(self.change_type);
        payload["oldPath"] = json!(self.old_path);
        payload["newPath"] = json!(self.path);
        payload
    }
}

/// Whether lines may follow the last hunk of `file`. Fewer lines of context after the last
/// change than Git writes say that the file ends there.
pub fn may_have_rest(file: &File) -> bool {
    if !matches!(file.change, Change::Modified | Change::Renamed) || file.lines.is_empty() {
        return false;
    }
    match file.rest {
        Some(rest) => rest > 0,
        None => {
            let trailing = file.lines.iter().rev();
            let trailing = trailing
                .filter(|line| line.kind != LineKind::Note)
                .take_while(|line| line.kind == LineKind::Context);
            trailing.count() >= CONTEXT
        }
    }
}

fn bare(line: &str) -> impl Iterator<Item = char> {
    line.chars().filter(|ch| !ch.is_whitespace())
}

/// Whether the contents are still the ones the file's patch was made from. Lines are compared
/// without their whitespace: a diff that hides it prints context from one side only.
pub fn reproduces(document: &Document, file: &File, old: &str, new: &str) -> bool {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let same = |held: &[&str], number: u32, text: &str| {
        let line = (number as usize).checked_sub(1).and_then(|at| held.get(at));
        line.is_some_and(|line| bare(line).eq(bare(text)))
    };
    file.lines.iter().all(|line| {
        let text = document.text(file, line);
        match line.kind {
            LineKind::Added => same(&new, line.new, text),
            LineKind::Removed => same(&old, line.old, text),
            LineKind::Context => same(&new, line.new, text) && same(&old, line.old, text),
            LineKind::Hunk | LineKind::Note => true,
        }
    })
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::super::patch::tests::section;
    use super::*;

    fn numbered(count: u32, changed: u32) -> String {
        (1..=count)
            .map(|line| {
                if line == changed {
                    "new\n".to_owned()
                } else {
                    format!("{line}\n")
                }
            })
            .collect()
    }

    #[test]
    fn shows_the_lines_before_a_hunk_and_after_the_last() {
        let mut document = Document::read(vec![section(
            "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -7,7 +7,7 @@\n 7\n 8\n 9\n-10\n+new\n 11\n 12\n 13\n",
        )]);
        let (old, new) = (numbered(20, 0), numbered(20, 10));
        assert!(reproduces(&document, &document.files[0], &old, &new));
        assert!(!reproduces(&document, &document.files[0], &new, &old));
        assert!(may_have_rest(&document.files[0]));

        document.expand(0, Some(0), &new);
        assert_eq!(Document::left_out(&document.files[0], 0), 0);
        let first = document.files[0].lines[1];
        assert_eq!((first.old, first.new), (1, 1));
        assert_eq!(document.text(&document.files[0], &first), "1");

        document.expand(0, None, &new);
        let file = &document.files[0];
        let last = file.lines[file.lines.len() - 1];
        assert_eq!((last.old, last.new), (20, 20));
        assert_eq!(file.rest, Some(0));
        assert!(!may_have_rest(file));
    }
}
