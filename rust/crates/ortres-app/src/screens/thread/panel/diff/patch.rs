//! Reads what `git diff` prints into files and lines, as `@pierre/diffs` does for the web app
//! (`apps/web/src/lib/diffRendering.ts`). Lines stay in the patch's own text: a diff can be
//! 10 MB, and only what is on screen is ever copied.

use super::expand::STEP;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use ortres_client::diff_file_order::{OrderableDiffFile, order_diff_files_for_review};
use ortres_client::locale_compare::locale_compare;
use ortres_shared::git_patch_path::unquote_git_patch_path;

/// `CHECKPOINT_DIFF_TRUNCATED_MARKER`
const TRUNCATED_MARKER: &str = "\n\n[truncated]";
/// An import is short, and the search for one takes the square of a line's length.
const LONGEST_IMPORT: usize = 1_000;
const TAB_COLUMNS: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    /// Where a hunk is, as Git writes it.
    Hunk,
    Context,
    Added,
    Removed,
    /// `\ No newline at end of file`
    Note,
}

/// One line of a file, by where its text is in the section's patch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    start: u32,
    end: u32,
    /// Line numbers before and after; 0 where the line is not there.
    pub old: u32,
    pub new: u32,
    pub kind: LineKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Change {
    #[default]
    Modified,
    Added,
    Deleted,
    Renamed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct File {
    /// Names the file across reloads: its paths, its change and which of several alike it is.
    pub key: String,
    pub path: String,
    /// Where it was, when it moved.
    pub previous: Option<String>,
    pub change: Change,
    pub binary: bool,
    pub lines: Vec<Line>,
    pub added: u64,
    pub removed: u64,
    /// The width of its longest line in characters.
    pub columns: u32,
    /// The lines after the last hunk that are not shown, once the contents have told.
    pub rest: Option<u32>,
    pub(super) section: usize,
}

/// One repository's patch and where that repository is from the thread's folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Section {
    pub folder: String,
    pub patch: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Document {
    /// Shared, so that a copy of the document holds no second copy of the text.
    sections: Vec<Arc<Section>>,
    pub files: Vec<File>,
    pub added: u64,
    pub removed: u64,
    /// The server left out what went over its size limit.
    pub truncated: bool,
    /// The text is no patch this can read; the one file holds it as it is.
    pub raw: bool,
    pub last_line_number: u32,
}

impl Line {
    /// The number to show: in the old file or the new one, whichever has the line.
    pub fn number(&self, before: bool) -> u32 {
        let (first, second) = if before {
            (self.old, self.new)
        } else {
            (self.new, self.old)
        };
        if first > 0 { first } else { second }
    }
}

impl Document {
    /// Reads and orders the files. Slow for a large diff: never call it while drawing.
    pub fn read(sections: Vec<Section>) -> Self {
        let mut document = Self {
            truncated: sections
                .iter()
                .any(|section| section.patch.ends_with(TRUNCATED_MARKER)),
            sections: sections
                .into_iter()
                // Lines are found by 32-bit offsets; the server stops at 10 MB.
                .filter(|section| u32::try_from(section.patch.len()).is_ok())
                .filter(|section| !section.patch.trim().is_empty())
                .map(Arc::new)
                .collect(),
            ..Self::default()
        };
        for index in 0..document.sections.len() {
            let mut files = read_files(&document.sections[index].patch, index);
            if files.is_empty() {
                return document.into_raw();
            }
            let folder = document.sections[index].folder.trim_end_matches('/');
            if !folder.is_empty() && folder != "." {
                for file in &mut files {
                    file.path = format!("{folder}/{}", file.path);
                    if let Some(previous) = &mut file.previous {
                        *previous = format!("{folder}/{previous}");
                    }
                }
            }
            document.files.append(&mut files);
        }
        document.order();
        document.name_files();
        for file in &document.files {
            document.added += file.added;
            document.removed += file.removed;
            for line in &file.lines {
                document.last_line_number = document.last_line_number.max(line.old).max(line.new);
            }
        }
        document
    }

    /// The files of a comparison whose patches are read one by one, by path.
    pub fn listed(mut files: Vec<File>) -> Self {
        files.sort_by(|a, b| locale_compare(&a.path, &b.path));
        let mut document = Self::default();
        for mut file in files {
            file.section = usize::MAX;
            document.added += file.added;
            document.removed += file.removed;
            document.files.push(file);
        }
        document.name_files();
        document
    }

    /// Takes the lines of the file at `file` from its own patch. `false` when the patch has
    /// no such file. The counts stay those of the list.
    pub fn fill(&mut self, file: usize, patch: &Document) -> bool {
        let Some(held) = self.files.get_mut(file) else {
            return false;
        };
        let read = match &*patch.files {
            _ if patch.raw => None,
            [only] => Some(only),
            files => files.iter().find(|read| read.path == held.path),
        };
        let Some((read, section)) = read.and_then(|read| {
            let section = patch.sections.get(read.section)?;
            Some((read, Arc::clone(section)))
        }) else {
            return false;
        };
        held.change = read.change;
        held.binary = read.binary;
        held.columns = read.columns;
        held.rest = None;
        held.lines.clone_from(&read.lines);
        // A file read again takes its old place.
        match self.sections.get_mut(held.section) {
            Some(slot) => *slot = section,
            None => {
                held.section = self.sections.len();
                self.sections.push(section);
            }
        }
        for line in &held.lines {
            self.last_line_number = self.last_line_number.max(line.old).max(line.new);
        }
        true
    }

    /// Keeps the lines `old` holds of the files named in `keys`, until they are read again.
    pub fn carry(&mut self, old: &Document, keys: impl Fn(&str) -> bool) {
        let places: HashMap<&str, &File> = old
            .files
            .iter()
            .filter(|file| keys(&file.key))
            .map(|file| (file.key.as_str(), file))
            .collect();
        for file in &mut self.files {
            let Some(was) = places.get(file.key.as_str()) else {
                continue;
            };
            let Some(section) = old.sections.get(was.section) else {
                continue;
            };
            file.lines.clone_from(&was.lines);
            file.binary = was.binary;
            file.columns = was.columns;
            file.section = self.sections.len();
            self.sections.push(Arc::clone(section));
            self.last_line_number = self.last_line_number.max(old.last_line_number);
        }
    }

    /// Shows lines that differ only in whitespace as unchanged (`hideWhitespaceChanges`). A
    /// file's counts stay those of the patch.
    pub fn hide_whitespace(&mut self) {
        for index in 0..self.files.len() {
            let lines = without_whitespace_changes(self, &self.files[index]);
            self.files[index].lines = lines;
        }
    }

    /// Shows up to [`STEP`] of the lines left out before the hunk at `hunk`, the ones next to
    /// it, or without one the lines after the last hunk. `contents` is the file after the change.
    pub fn expand(&mut self, file: usize, hunk: Option<usize>, contents: &str) {
        let Some(held) = self.files.get_mut(file) else {
            return;
        };
        let Some(section) = self.sections.get_mut(held.section) else {
            return;
        };
        let section = Arc::make_mut(section);
        let numbers = |line: &Line| (line.old, line.new);
        let count = u32::try_from(contents.lines().count()).unwrap_or(u32::MAX);
        // The numbers of the first line to show, how many, and where they go.
        let (old, new, shown, at) = match hunk {
            Some(hunk) => {
                let left = Self::left_out(held, hunk);
                let after = held.lines.get(hunk + 1..).unwrap_or_default();
                // The nearest line below that stands on both sides tells how the two count.
                let Some((old, new)) = after
                    .iter()
                    .find(|line| line.kind == LineKind::Context)
                    .map(numbers)
                    .or_else(|| {
                        let old = after.iter().map(|line| line.old).find(|old| *old > 0);
                        let new = after.iter().map(|line| line.new).find(|new| *new > 0);
                        old.zip(new)
                    })
                else {
                    return;
                };
                let first_new = after.iter().map(|line| line.new).find(|number| *number > 0);
                let end = first_new.unwrap_or(new);
                let shown = left.min(STEP).min(end.saturating_sub(1));
                let start = end - shown;
                let Some(old) = (start + old).checked_sub(new) else {
                    return;
                };
                (old, start, shown, hunk + 1)
            }
            None => {
                let last_old = held
                    .lines
                    .iter()
                    .rev()
                    .map(|line| line.old)
                    .find(|n| *n > 0);
                let last_new = held
                    .lines
                    .iter()
                    .rev()
                    .map(|line| line.new)
                    .find(|n| *n > 0);
                let (Some(old), Some(new)) = (last_old, last_new) else {
                    return;
                };
                let left = count.saturating_sub(new);
                let shown = left.min(STEP);
                held.rest = Some(left - shown);
                (old + 1, new + 1, shown, held.lines.len())
            }
        };
        let texts = contents.lines().skip(new.saturating_sub(1) as usize);
        let mut added = Vec::new();
        for (index, text) in (0..shown).zip(texts) {
            // The text goes behind the patch, so that the lines already held keep their places.
            let start = section.patch.len();
            section.patch.push_str(text);
            let (Ok(from), Ok(to)) = (u32::try_from(start), u32::try_from(section.patch.len()))
            else {
                break;
            };
            held.columns = held.columns.max(columns(text));
            added.push(Line {
                start: from,
                end: to,
                old: old + index,
                new: new + index,
                kind: LineKind::Context,
            });
        }
        held.lines.splice(at..at, added);
        for line in &held.lines {
            self.last_line_number = self.last_line_number.max(line.old).max(line.new);
        }
    }

    fn into_raw(mut self) -> Self {
        let patches: Vec<String> = self
            .sections
            .drain(..)
            .map(|section| section.patch.clone())
            .collect();
        let patch = patches.join("\n");
        let mut file = File::default();
        for (range, text) in lines_of(&patch) {
            file.push(range, text, LineKind::Context, 0, 0);
        }
        self.sections.push(Arc::new(Section {
            folder: String::new(),
            patch,
        }));
        self.files = vec![file];
        self.raw = true;
        self
    }

    /// Files in the order a reviewer reads them.
    fn order(&mut self) {
        let orderable: Vec<Orderable> = self
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| self.orderable(index, file))
            .collect();
        let order: Vec<usize> = order_diff_files_for_review(&orderable)
            .into_iter()
            .map(|file| file.index)
            .collect();
        let mut files: Vec<Option<File>> = std::mem::take(&mut self.files)
            .into_iter()
            .map(Some)
            .collect();
        self.files = order
            .into_iter()
            .filter_map(|index| files.get_mut(index)?.take())
            .collect();
    }

    fn orderable(&self, index: usize, file: &File) -> Orderable {
        let imports = |kind: LineKind| {
            file.lines
                .iter()
                .filter(|line| line.kind == kind)
                .map(|line| self.text(file, line))
                .filter(|text| text.len() <= LONGEST_IMPORT && may_import(text))
                .map(str::to_owned)
                .collect()
        };
        Orderable {
            index,
            path: file.path.clone(),
            added: imports(LineKind::Added),
            removed: imports(LineKind::Removed),
        }
    }

    /// `buildFileDiffEntries`
    fn name_files(&mut self) {
        let mut seen: HashMap<String, usize> = HashMap::new();
        for file in &mut self.files {
            let previous = file.previous.as_ref().unwrap_or(&file.path);
            let key = format!("{previous}\0{}\0{:?}", file.path, file.change);
            let count = seen.entry(key.clone()).or_default();
            file.key = match *count {
                0 => key,
                count => format!("{key}\0{count}"),
            };
            *count += 1;
        }
    }

    /// How many unchanged lines the patch leaves out before the hunk that starts at `hunk`.
    pub fn left_out(file: &File, hunk: usize) -> u32 {
        let Some(next) = file.lines.get(hunk + 1) else {
            return 0;
        };
        let by_new = next.new > 0;
        let number = |line: &Line| if by_new { line.new } else { line.old };
        let before = file.lines[..hunk].iter().rev().map(number);
        let last = before.into_iter().find(|number| *number > 0).unwrap_or(0);
        number(next).saturating_sub(last + 1)
    }

    pub fn text(&self, file: &File, line: &Line) -> &str {
        self.sections
            .get(file.section)
            .and_then(|section| section.patch.get(line.start as usize..line.end as usize))
            .unwrap_or_default()
    }
}

struct Orderable {
    index: usize,
    path: String,
    added: Vec<String>,
    removed: Vec<String>,
}

impl OrderableDiffFile for Orderable {
    fn path(&self) -> &str {
        &self.path
    }
    fn addition_lines(&self) -> &[String] {
        &self.added
    }
    fn deletion_lines(&self) -> &[String] {
        &self.removed
    }
}

fn may_import(line: &str) -> bool {
    let line = line.as_bytes();
    let holds = |word: &[u8]| {
        line.windows(word.len())
            .any(|part| part.eq_ignore_ascii_case(word))
    };
    holds(b"from") || holds(b"import") || holds(b"require")
}

/// The lines of `text` and where they are, without their ends.
/// A block this large is left as it is rather than compared line by line.
const LARGEST_BLOCK: usize = 4_000_000;

fn without_whitespace_changes(document: &Document, file: &File) -> Vec<Line> {
    let bare = |line: &Line| -> String {
        let text = document.text(file, line);
        text.chars().filter(|ch| !ch.is_whitespace()).collect()
    };
    let changed = |line: &Line| matches!(line.kind, LineKind::Added | LineKind::Removed);
    let mut lines = Vec::with_capacity(file.lines.len());
    for block in file.lines.chunk_by(|a, b| changed(a) == changed(b)) {
        let side = |kind: LineKind| -> Vec<(Line, String)> {
            let held = block.iter().filter(|line| line.kind == kind);
            held.map(|line| (*line, bare(line))).collect()
        };
        let (old, new) = (side(LineKind::Removed), side(LineKind::Added));
        if old.is_empty() || new.is_empty() || old.len().saturating_mul(new.len()) > LARGEST_BLOCK {
            lines.extend_from_slice(block);
            continue;
        }
        // The longest run of lines both sides have, from each pair of places to the end.
        let width = new.len() + 1;
        let mut common = vec![0_u32; (old.len() + 1) * width];
        for i in (0..old.len()).rev() {
            for j in (0..new.len()).rev() {
                common[i * width + j] = if old[i].1 == new[j].1 {
                    common[(i + 1) * width + j + 1] + 1
                } else {
                    common[(i + 1) * width + j].max(common[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        let (mut removed, mut added) = (Vec::new(), Vec::new());
        while i < old.len() || j < new.len() {
            if i < old.len() && j < new.len() && old[i].1 == new[j].1 {
                lines.append(&mut removed);
                lines.append(&mut added);
                lines.push(Line {
                    old: old[i].0.old,
                    kind: LineKind::Context,
                    ..new[j].0
                });
                (i, j) = (i + 1, j + 1);
            } else if j >= new.len()
                || (i < old.len() && common[(i + 1) * width + j] >= common[i * width + j + 1])
            {
                removed.push(old[i].0);
                i += 1;
            } else {
                added.push(new[j].0);
                j += 1;
            }
        }
        lines.append(&mut removed);
        lines.append(&mut added);
    }
    lines
}

fn lines_of(text: &str) -> impl Iterator<Item = (Range<usize>, &str)> {
    let mut start = 0;
    text.split_inclusive('\n').map(move |line| {
        let from = start;
        start += line.len();
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        (from..from + line.len(), line)
    })
}

fn columns(text: &str) -> u32 {
    text.chars()
        .map(|character| match character {
            '\t' => TAB_COLUMNS,
            // Scripts from Hangul on are drawn twice as wide.
            '\u{1100}'.. => 2,
            _ => 1,
        })
        .fold(0, u32::saturating_add)
}

impl File {
    fn push(&mut self, range: Range<usize>, text: &str, kind: LineKind, old: u32, new: u32) {
        let (Ok(start), Ok(end)) = (u32::try_from(range.start), u32::try_from(range.end)) else {
            return;
        };
        self.columns = self.columns.max(columns(text));
        self.lines.push(Line {
            start,
            end,
            old,
            new,
            kind,
        });
    }
}

/// How much of a hunk is still to come, and the numbers of its next lines.
struct Hunk {
    old_left: u32,
    new_left: u32,
    old: u32,
    new: u32,
}

impl Hunk {
    /// `parseHunkHeader`
    fn parse(line: &str) -> Option<Self> {
        let ranges = line.strip_prefix("@@ -")?;
        let (ranges, _) = ranges.split_once(" @@")?;
        let (old, new) = ranges.split_once(" +")?;
        let read = |range: &str| -> Option<(u32, u32)> {
            match range.split_once(',') {
                Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
                None => Some((range.parse().ok()?, 1)),
            }
        };
        let (old, old_left) = read(old)?;
        let (new, new_left) = read(new)?;
        Some(Self {
            old_left,
            new_left,
            old,
            new,
        })
    }

    fn is_open(&self) -> bool {
        self.old_left > 0 || self.new_left > 0
    }

    fn next_old(&mut self) -> u32 {
        self.old_left = self.old_left.saturating_sub(1);
        let number = self.old;
        self.old = self.old.saturating_add(1);
        number
    }

    fn next_new(&mut self) -> u32 {
        self.new_left = self.new_left.saturating_sub(1);
        let number = self.new;
        self.new = self.new.saturating_add(1);
        number
    }
}

fn read_files(patch: &str, section: usize) -> Vec<File> {
    let mut files: Vec<File> = Vec::new();
    let mut hunk: Option<Hunk> = None;
    for (range, line) in lines_of(patch) {
        if let Some(names) = line.strip_prefix("diff --git ") {
            let (previous, path) = header_paths(names);
            files.push(File {
                previous: (previous != path).then_some(previous),
                path,
                section,
                ..File::default()
            });
            hunk = None;
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        let body = range.start + 1..range.end;
        match (&mut hunk, line.as_bytes().first()) {
            (Some(hunk), Some(b' ')) if hunk.is_open() => {
                let (old, new) = (hunk.next_old(), hunk.next_new());
                file.push(body, &line[1..], LineKind::Context, old, new);
            }
            (Some(hunk), Some(b'+')) if hunk.is_open() => {
                file.added += 1;
                let new = hunk.next_new();
                file.push(body, &line[1..], LineKind::Added, 0, new);
            }
            (Some(hunk), Some(b'-')) if hunk.is_open() => {
                file.removed += 1;
                let old = hunk.next_old();
                file.push(body, &line[1..], LineKind::Removed, old, 0);
            }
            (Some(_), Some(b'\\')) => file.push(range, line, LineKind::Note, 0, 0),
            _ => {
                if let Some(next) = Hunk::parse(line) {
                    file.push(range, line, LineKind::Hunk, 0, 0);
                    hunk = Some(next);
                } else if hunk.is_none() {
                    file.read_header(line);
                }
            }
        }
    }
    for file in &mut files {
        if file.change != Change::Renamed {
            file.previous = None;
        }
    }
    files
}

impl File {
    /// One of the lines between `diff --git` and the first hunk.
    fn read_header(&mut self, line: &str) {
        let after = |start: &str| line.strip_prefix(start);
        if let Some(name) = after("--- ") {
            if let Some(name) = side_path(name) {
                self.previous = Some(name.clone());
                self.path = name;
            }
        } else if let Some(name) = after("+++ ") {
            if let Some(name) = side_path(name) {
                self.path = name;
            }
        } else if line.starts_with("new file mode") {
            self.change = Change::Added;
        } else if line.starts_with("deleted file mode") {
            self.change = Change::Deleted;
        } else if line.starts_with("similarity index") {
            self.change = Change::Renamed;
        } else if let Some(name) = after("rename from ").or_else(|| after("copy from ")) {
            self.previous = Some(unquoted(name));
        } else if let Some(name) = after("rename to ").or_else(|| after("copy to ")) {
            self.path = unquoted(name);
        } else if line.starts_with("GIT binary patch")
            || (line.starts_with("Binary files ") && line.ends_with(" differ"))
        {
            self.binary = true;
        }
    }
}

fn unquoted(name: &str) -> String {
    if name.starts_with('"') {
        unquote_git_patch_path(name)
    } else {
        name.to_owned()
    }
}

fn without_side(name: String) -> String {
    match name.strip_prefix("a/").or_else(|| name.strip_prefix("b/")) {
        Some(name) => name.to_owned(),
        None => name,
    }
}

/// The path of a `---` or `+++` line, unless that side has no file. Git ends one that has a
/// space with a tab.
fn side_path(name: &str) -> Option<String> {
    let name = name.split('\t').next().unwrap_or(name);
    (name != "/dev/null").then(|| without_side(unquoted(name)))
}

/// The two paths of `diff --git a/x b/x`. A path can itself hold ` b/`, so the split that gives
/// one name twice wins; a file that moved also says so in lines of its own.
fn header_paths(names: &str) -> (String, String) {
    let half = names.len() / 2;
    if let (Some(old), Some(" "), Some(new)) = (
        names.get(..half),
        names.get(half..half + 1),
        names.get(half + 1..),
    ) {
        let old = without_side(unquoted(old));
        let new = without_side(unquoted(new));
        if old == new {
            return (old, new);
        }
    }
    let split = names.find(" b/").or_else(|| names.find(" \"b/"));
    let (old, new) = match split {
        Some(at) => (&names[..at], &names[at + 1..]),
        None => (names, names),
    };
    (without_side(unquoted(old)), without_side(unquoted(new)))
}

#[cfg(test)]
pub(in crate::screens::thread::panel) mod tests {
    use super::*;

    pub fn section(patch: &str) -> Section {
        Section {
            folder: String::new(),
            patch: patch.to_owned(),
        }
    }

    pub fn edit(path: &str, line: &str) -> String {
        format!(
            "diff --git a/{path} b/{path}\nindex 1..2 100644\n--- a/{path}\n+++ b/{path}\n\
             @@ -1,2 +1,2 @@ fn main\n same\n-old\n+{line}\n"
        )
    }

    fn read(patch: &str) -> Document {
        Document::read(vec![section(patch)])
    }

    fn paths(document: &Document) -> Vec<&str> {
        document
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect()
    }

    fn shown(document: &Document, file: usize) -> Vec<(LineKind, u32, u32, &str)> {
        let file = &document.files[file];
        file.lines
            .iter()
            .map(|line| (line.kind, line.old, line.new, document.text(file, line)))
            .collect()
    }

    #[test]
    fn each_side_counts_its_own_lines() {
        let document = read("diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1,2 @@\n+new\n same\n");
        let lines = &document.files[0].lines;
        assert_eq!((lines[2].number(true), lines[2].number(false)), (1, 2));
        assert_eq!((lines[1].number(true), lines[1].number(false)), (1, 1));
    }

    #[test]
    fn a_change_of_whitespace_reads_as_unchanged() {
        let mut document = read(
            "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1,3 +1,3 @@\n-one\n-two\n-three\n+  one\n+2\n+three \n",
        );
        document.hide_whitespace();
        assert_eq!(
            shown(&document, 0)[1..],
            [
                (LineKind::Context, 1, 1, "  one"),
                (LineKind::Removed, 2, 0, "two"),
                (LineKind::Added, 0, 2, "2"),
                (LineKind::Context, 3, 3, "three "),
            ]
        );
        assert_eq!((document.files[0].added, document.files[0].removed), (3, 3));
    }

    #[test]
    fn counts_the_lines_between_hunks() {
        let document = read(
            "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -8,2 +8,3 @@\n one\n+new\n two\n\
             @@ -20 +21 @@\n-x\n+y\n",
        );
        let file = &document.files[0];
        assert_eq!(Document::left_out(file, 0), 7);
        assert_eq!(Document::left_out(file, 4), 10);
        let start = read(&edit("a.rs", "x"));
        assert_eq!(Document::left_out(&start.files[0], 0), 0);
    }

    #[test]
    fn reads_lines_with_their_numbers() {
        let document = read(
            "diff --git a/a.rs b/a.rs\nindex 1..2 100644\n--- a/a.rs\n+++ b/a.rs\n\
             @@ -8,3 +9,3 @@ fn x\n one\r\n--- two\n+++ three\n\\ No newline at end of file\n \n\
             @@ -40 +41,2 @@\n-x\n+\n+y\n",
        );
        assert_eq!(
            shown(&document, 0),
            [
                (LineKind::Hunk, 0, 0, "@@ -8,3 +9,3 @@ fn x"),
                (LineKind::Context, 8, 9, "one"),
                (LineKind::Removed, 9, 0, "-- two"),
                (LineKind::Added, 0, 10, "++ three"),
                (LineKind::Note, 0, 0, "\\ No newline at end of file"),
                (LineKind::Context, 10, 11, ""),
                (LineKind::Hunk, 0, 0, "@@ -40 +41,2 @@"),
                (LineKind::Removed, 40, 0, "x"),
                (LineKind::Added, 0, 41, ""),
                (LineKind::Added, 0, 42, "y"),
            ]
        );
        assert_eq!((document.added, document.removed), (3, 2));
        assert_eq!(document.last_line_number, 42);
        assert!(!document.raw && !document.truncated);
    }

    #[test]
    fn tells_new_deleted_moved_and_binary_files_apart() {
        let document = read(
            "diff --git a/1.txt b/1.txt\nnew file mode 100644\nindex 0..1\n--- /dev/null\n\
             +++ b/1.txt\n@@ -0,0 +1 @@\n+a\n\
             diff --git a/2.txt b/2.txt\ndeleted file mode 100644\nindex 1..0\n--- a/2.txt\n\
             +++ /dev/null\n@@ -1 +0,0 @@\n-a\n\
             diff --git a/old b/x.txt b/3.txt\nsimilarity index 100%\nrename from old b/x.txt\n\
             rename to 3.txt\n\
             diff --git a/4 b/4.png b/4 b/4.png\nindex 1..2 100644\n\
             Binary files a/4 b/4.png and b/4 b/4.png differ\n\
             diff --git a/5.sh b/5.sh\nold mode 100644\nnew mode 100755\n",
        );
        let read: Vec<_> = document
            .files
            .iter()
            .map(|file| {
                (
                    file.path.as_str(),
                    file.previous.as_deref(),
                    file.change,
                    file.binary,
                )
            })
            .collect();
        assert_eq!(read.len(), 5);
        for expected in [
            ("1.txt", None, Change::Added, false),
            ("2.txt", None, Change::Deleted, false),
            ("3.txt", Some("old b/x.txt"), Change::Renamed, false),
            ("4 b/4.png", None, Change::Modified, true),
            ("5.sh", None, Change::Modified, false),
        ] {
            assert!(read.contains(&expected), "{expected:?} in {read:?}");
        }
    }

    // "reads the octal a host with core.quotePath on writes for a name outside ASCII" and "reads
    // both sides of a rename under the names they really have" in diffRendering.test.ts.
    #[test]
    fn reads_quoted_names() {
        let document = read(
            "diff --git \"a/caf\\303\\251.txt\" \"b/caf\\303\\251.txt\"\nindex 1..2 100644\n\
             --- \"a/caf\\303\\251.txt\"\n+++ \"b/caf\\303\\251.txt\"\n@@ -1 +1 @@\n-a\n+b\n",
        );
        assert_eq!(paths(&document), ["café.txt"]);
        let moved = read(
            "diff --git \"a/\\303\\251.txt\" b/e.txt\nsimilarity index 90%\n\
             rename from \"\\303\\251.txt\"\nrename to e.txt\n--- \"a/\\303\\251.txt\"\n\
             +++ b/e.txt\n@@ -1 +1 @@\n-a\n+b\n",
        );
        assert_eq!(paths(&moved), ["e.txt"]);
        assert_eq!(moved.files[0].previous.as_deref(), Some("é.txt"));
    }

    // "keeps %s blank lines without a final newline" and "keeps whitespace at the end of the last
    // hunk".
    #[test]
    fn keeps_blank_lines_at_the_end() {
        for (sign, kind) in [('+', LineKind::Added), ('-', LineKind::Removed)] {
            let document = read(&format!(
                "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1,2 +1,2 @@\n{sign}\n{sign}"
            ));
            let kinds: Vec<_> = document.files[0].lines[1..]
                .iter()
                .map(|line| line.kind)
                .collect();
            assert_eq!(kinds, [kind, kind]);
        }
        let document = read("diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-a\n+a  \n");
        let file = &document.files[0];
        assert_eq!(document.text(file, &file.lines[2]), "a  ");
    }

    // "names each repository's files from the shared folder and keeps equal paths apart" and
    // "gives nothing when every section is empty".
    #[test]
    fn puts_repositories_in_their_folders() {
        let in_folder = |folder: &str| Section {
            folder: folder.to_owned(),
            patch: edit("src/a.rs", "new"),
        };
        let document = Document::read(vec![in_folder(""), in_folder("api"), in_folder("../web")]);
        let mut found = paths(&document);
        found.sort_unstable();
        assert_eq!(found, ["../web/src/a.rs", "api/src/a.rs", "src/a.rs"]);
        let empty = Document::read(vec![section(""), section("\n")]);
        assert!(empty.files.is_empty() && !empty.raw);
    }

    // "gives a type change its own identity per block" and "retains repeated blocks and their
    // keys when content changes or other files appear".
    #[test]
    fn names_repeated_files_apart_and_alike_across_reloads() {
        let twice = read(&(edit("a.rs", "one") + &edit("a.rs", "two")));
        let keys = |document: &Document| -> Vec<String> {
            document.files.iter().map(|file| file.key.clone()).collect()
        };
        let before = keys(&twice);
        assert_ne!(before[0], before[1]);
        let later = read(&(edit("0.rs", "x") + &edit("a.rs", "three") + &edit("a.rs", "four")));
        assert_eq!(keys(&later)[1..], before[..]);
        let link = read(
            "diff --git a/l b/l\ndeleted file mode 100644\n--- a/l\n+++ /dev/null\n@@ -1 +0,0 @@\n-a\n\
             diff --git a/l b/l\nnew file mode 120000\n--- /dev/null\n+++ b/l\n@@ -0,0 +1 @@\n+b\n",
        );
        assert_ne!(link.files[0].key, link.files[1].key);
    }

    #[test]
    fn orders_files_for_review() {
        let patch = edit("pnpm-lock.yaml", "x")
            + &edit("src/b.test.ts", "x")
            + &edit("src/a.ts", "import { b } from \"./b\";")
            + &edit("src/b.ts", "x");
        assert_eq!(
            paths(&read(&patch)),
            ["src/b.ts", "src/a.ts", "src/b.test.ts", "pnpm-lock.yaml"]
        );
    }

    #[test]
    fn a_cut_diff_keeps_what_arrived() {
        let mut patch = edit("a.rs", "new") + &edit("b.rs", "new");
        patch.truncate(patch.len() - 6);
        patch.push_str(TRUNCATED_MARKER);
        let document = read(&patch);
        assert!(document.truncated);
        assert_eq!(paths(&document), ["a.rs", "b.rs"]);
        assert_eq!(document.files[1].lines.len(), 3);
    }

    #[test]
    fn text_that_is_no_patch_stays_as_it_is() {
        let document = read("hello\nworld");
        assert!(document.raw);
        assert_eq!(document.files.len(), 1);
        assert_eq!(shown(&document, 0)[1].3, "world");
    }

    #[test]
    fn a_very_long_line_does_not_hold_up_the_order() {
        let document = read(&edit("a.js", &"import(\"x\");".repeat(200_000)));
        assert_eq!(document.files[0].columns, 2_400_000);
    }
}
