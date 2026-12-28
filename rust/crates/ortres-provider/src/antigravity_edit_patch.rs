//! Antigravity edit preview patches: port of `antigravityEditPatch` (with `snippetHunks` and
//! `changedLines`) from `apps/server/src/provider/acp/AntigravityEditLocation.ts`, and of the parts
//! of jsdiff `diff@8.0.3` it uses (`diffLines`, `structuredPatch`, `formatPatch` with
//! `FILE_HEADERS_ONLY`), so previews are byte-identical to the TS ones.

use std::collections::HashMap;

use serde_json::Value;

use crate::antigravity_edit_input::{
    AntigravityEditInput, announced_line, decode_edit_input, line_of, unique_start_line,
};
use crate::antigravity_tool_text::SNIPPET_LABEL;

/// The live preview runs synchronously. One budget covers every chunk in a call: the generic
/// ACP formatter's edit-distance limit, plus a size limit that skips diffing entirely.
pub const EDIT_DIFF_BUDGET: usize = 1_000;
/// Compared with UTF-16 lengths (`TargetContent.length + ReplacementContent.length`).
pub const EDIT_TEXT_BUDGET: usize = 256 * 1024;

/// `readPreEditFile`: the pre-edit file text, or `None` when it cannot be read.
pub type PreEditFileReader<'a> = &'a dyn Fn(&str) -> Option<String>;

/// What `antigravityEditPatch` gives when it recognizes an edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AntigravityEditPatch {
    /// A unified diff with file headers.
    Patch(String),
    /// `ANTIGRAVITY_EDIT_DIFF_OMITTED`: the edit is too large or too uncertain to preview
    /// cheaply; the turn's checkpoint diff still shows it.
    Omitted,
}

// ---------------------------------------------------------------------------------------------
// jsdiff 8.0.3
// ---------------------------------------------------------------------------------------------

/// jsdiff `StructuredPatchHunk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredPatchHunk {
    pub old_start: i64,
    pub old_lines: i64,
    pub new_start: i64,
    pub new_lines: i64,
    pub lines: Vec<String>,
}

/// A jsdiff change object.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    value: String,
    added: bool,
    removed: bool,
}

#[derive(Debug, Clone, Copy)]
struct Component {
    count: usize,
    added: bool,
    removed: bool,
    previous: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
struct PathState {
    old_pos: i64,
    last: Option<usize>,
}

/// jsdiff's line `tokenize`: each line with its `\n` (or `\r\n`), the final empty token dropped.
fn tokenize_lines(value: &str) -> Vec<&str> {
    value.split_inclusive('\n').collect()
}

/// jsdiff `Diff` (base.js) specialized to lines without options other than `maxEditLength`.
struct LineDiff<'a> {
    old: Vec<&'a str>,
    new: Vec<&'a str>,
    components: Vec<Component>,
}

impl<'a> LineDiff<'a> {
    fn add_to_path(
        &mut self,
        path: PathState,
        added: bool,
        removed: bool,
        old_pos_inc: i64,
    ) -> PathState {
        let last = path
            .last
            .and_then(|index| self.components.get(index).copied());
        let component = match last {
            Some(last) if last.added == added && last.removed == removed => Component {
                count: last.count + 1,
                added,
                removed,
                previous: last.previous,
            },
            _ => Component {
                count: 1,
                added,
                removed,
                previous: path.last,
            },
        };
        self.components.push(component);
        PathState {
            old_pos: path.old_pos + old_pos_inc,
            last: Some(self.components.len() - 1),
        }
    }

    fn extract_common(&mut self, base: &mut PathState, diagonal: i64) -> i64 {
        let new_len = self.new.len() as i64;
        let old_len = self.old.len() as i64;
        let mut old_pos = base.old_pos;
        let mut new_pos = old_pos - diagonal;
        let mut common = 0usize;
        while new_pos + 1 < new_len
            && old_pos + 1 < old_len
            && self.old[(old_pos + 1) as usize] == self.new[(new_pos + 1) as usize]
        {
            new_pos += 1;
            old_pos += 1;
            common += 1;
        }
        if common > 0 {
            self.components.push(Component {
                count: common,
                added: false,
                removed: false,
                previous: base.last,
            });
            base.last = Some(self.components.len() - 1);
        }
        base.old_pos = old_pos;
        new_pos
    }

    fn build_values(&self, last: Option<usize>) -> Vec<Change> {
        let mut chain = Vec::new();
        let mut next = last;
        while let Some(index) = next {
            let Some(component) = self.components.get(index) else {
                break;
            };
            chain.push(*component);
            next = component.previous;
        }
        chain.reverse();
        let mut new_pos = 0usize;
        let mut old_pos = 0usize;
        chain
            .into_iter()
            .map(|component| {
                let value = if component.removed {
                    let value = self.old[old_pos..old_pos + component.count].concat();
                    old_pos += component.count;
                    value
                } else {
                    let value = self.new[new_pos..new_pos + component.count].concat();
                    new_pos += component.count;
                    if !component.added {
                        old_pos += component.count;
                    }
                    value
                };
                Change {
                    value,
                    added: component.added,
                    removed: component.removed,
                }
            })
            .collect()
    }

    /// `diffWithOptionsObj` without a callback or timeout. `None` once the edit length passes
    /// `max_edit_length`.
    fn run(mut self, max_edit_length: Option<usize>) -> Option<Vec<Change>> {
        let new_len = self.new.len() as i64;
        let old_len = self.old.len() as i64;
        let mut edit_length: i64 = 1;
        let mut max = new_len + old_len;
        if let Some(limit) = max_edit_length {
            max = max.min(i64::try_from(limit).unwrap_or(i64::MAX));
        }
        let mut best: HashMap<i64, PathState> = HashMap::new();
        let mut seed = PathState {
            old_pos: -1,
            last: None,
        };
        let new_pos = self.extract_common(&mut seed, 0);
        if seed.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
            return Some(self.build_values(seed.last));
        }
        best.insert(0, seed);
        let mut min_diagonal = i64::MIN;
        let mut max_diagonal = i64::MAX;
        while edit_length <= max {
            let mut diagonal = min_diagonal.max(-edit_length);
            while diagonal <= max_diagonal.min(edit_length) {
                let remove_path = best.get(&(diagonal - 1)).copied();
                let add_path = best.get(&(diagonal + 1)).copied();
                if remove_path.is_some() {
                    best.remove(&(diagonal - 1));
                }
                let can_add = add_path.is_some_and(|add| {
                    let add_new_pos = add.old_pos - diagonal;
                    0 <= add_new_pos && add_new_pos < new_len
                });
                let can_remove = remove_path.is_some_and(|remove| remove.old_pos + 1 < old_len);
                if !can_add && !can_remove {
                    best.remove(&diagonal);
                    diagonal += 2;
                    continue;
                }
                let mut base = match (remove_path, add_path) {
                    (Some(remove), Some(add))
                        if !can_remove || (can_add && remove.old_pos < add.old_pos) =>
                    {
                        self.add_to_path(add, true, false, 0)
                    }
                    (None, Some(add)) => self.add_to_path(add, true, false, 0),
                    (Some(remove), _) => self.add_to_path(remove, false, true, 1),
                    (None, None) => {
                        diagonal += 2;
                        continue;
                    }
                };
                let new_pos = self.extract_common(&mut base, diagonal);
                if base.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
                    return Some(self.build_values(base.last));
                }
                best.insert(diagonal, base);
                if base.old_pos + 1 >= old_len {
                    max_diagonal = max_diagonal.min(diagonal - 1);
                }
                if new_pos + 1 >= new_len {
                    min_diagonal = min_diagonal.max(diagonal + 1);
                }
                diagonal += 2;
            }
            edit_length += 1;
        }
        None
    }
}

/// jsdiff `diffLines(old, new, { maxEditLength })`.
fn diff_lines(old: &str, new: &str, max_edit_length: Option<usize>) -> Option<Vec<Change>> {
    LineDiff {
        old: tokenize_lines(old),
        new: tokenize_lines(new),
        components: Vec::new(),
    }
    .run(max_edit_length)
}

/// jsdiff `splitLines`: lines with their trailing `\n` where present.
fn split_lines(text: &str) -> Vec<String> {
    let has_trailing_newline = text.ends_with('\n');
    let mut result: Vec<String> = text.split('\n').map(|line| format!("{line}\n")).collect();
    if has_trailing_newline {
        result.pop();
    } else if let Some(last) = result.last_mut() {
        last.pop();
    }
    result
}

/// jsdiff `structuredPatch(…, { context, maxEditLength }).hunks`; `None` when the diff gave up.
pub fn structured_patch_hunks(
    old: &str,
    new: &str,
    context: usize,
    max_edit_length: Option<usize>,
) -> Option<Vec<StructuredPatchHunk>> {
    let diff = diff_lines(old, new, max_edit_length)?;
    // Each change with its lines, plus the empty sentinel jsdiff appends to ease cleanup.
    let mut entries: Vec<(bool, bool, Vec<String>)> = diff
        .into_iter()
        .map(|change| (change.added, change.removed, split_lines(&change.value)))
        .collect();
    entries.push((false, false, Vec::new()));
    let context_lines =
        |lines: &[String]| -> Vec<String> { lines.iter().map(|line| format!(" {line}")).collect() };

    let mut hunks = Vec::new();
    let mut old_range_start: i64 = 0;
    let mut new_range_start: i64 = 0;
    let mut current_range: Vec<String> = Vec::new();
    let mut old_line: i64 = 1;
    let mut new_line: i64 = 1;
    let total = entries.len();
    for index in 0..total {
        let (added, removed, lines) = &entries[index];
        let count = lines.len() as i64;
        if *added || *removed {
            if old_range_start == 0 {
                old_range_start = old_line;
                new_range_start = new_line;
                if index > 0 {
                    let previous = &entries[index - 1].2;
                    current_range = if context > 0 {
                        let from = previous.len().saturating_sub(context);
                        context_lines(&previous[from..])
                    } else {
                        Vec::new()
                    };
                    old_range_start -= current_range.len() as i64;
                    new_range_start -= current_range.len() as i64;
                }
            }
            let marker = if *added { '+' } else { '-' };
            current_range.extend(lines.iter().map(|line| format!("{marker}{line}")));
            if *added {
                new_line += count;
            } else {
                old_line += count;
            }
        } else {
            if old_range_start != 0 {
                if lines.len() <= context * 2 && index + 2 < total {
                    // Overlapping
                    current_range.extend(context_lines(lines));
                } else {
                    let context_size = lines.len().min(context);
                    current_range.extend(context_lines(&lines[..context_size]));
                    hunks.push(StructuredPatchHunk {
                        old_start: old_range_start,
                        old_lines: old_line - old_range_start + context_size as i64,
                        new_start: new_range_start,
                        new_lines: new_line - new_range_start + context_size as i64,
                        lines: std::mem::take(&mut current_range),
                    });
                    old_range_start = 0;
                    new_range_start = 0;
                }
            }
            old_line += count;
            new_line += count;
        }
    }
    // Drop each line's `\n`, and mark lines that had none.
    for hunk in &mut hunks {
        let mut lines = Vec::with_capacity(hunk.lines.len());
        for line in hunk.lines.drain(..) {
            if let Some(stripped) = line.strip_suffix('\n') {
                lines.push(stripped.to_owned());
            } else {
                lines.push(line);
                lines.push("\\ No newline at end of file".to_owned());
            }
        }
        hunk.lines = lines;
    }
    Some(hunks)
}

/// jsdiff `formatPatch({ oldFileName: path, newFileName: path, hunks }, FILE_HEADERS_ONLY)`.
pub fn format_patch(path: &str, hunks: &[StructuredPatchHunk]) -> String {
    format_patch_between(path, path, hunks)
}

/// [`format_patch`] of a file whose name changes, or that is created from `/dev/null`.
pub fn format_patch_between(
    old_path: &str,
    new_path: &str,
    hunks: &[StructuredPatchHunk],
) -> String {
    let mut out = vec![format!("--- {old_path}"), format!("+++ {new_path}")];
    for hunk in hunks {
        // Unified Diff Format quirk: if the chunk size is 0, the first number is one lower.
        let old_start = if hunk.old_lines == 0 {
            hunk.old_start - 1
        } else {
            hunk.old_start
        };
        let new_start = if hunk.new_lines == 0 {
            hunk.new_start - 1
        } else {
            hunk.new_start
        };
        out.push(format!(
            "@@ -{old_start},{} +{new_start},{} @@",
            hunk.old_lines, hunk.new_lines
        ));
        out.extend(hunk.lines.iter().cloned());
    }
    format!("{}\n", out.join("\n"))
}

// ---------------------------------------------------------------------------------------------
// antigravityEditPatch
// ---------------------------------------------------------------------------------------------

/// `snippetHunks`.
fn snippet_hunks(old: &str, new: &str, max_edit_length: usize) -> Option<Vec<StructuredPatchHunk>> {
    let before = old.replace("\r\n", "\n");
    let after = new.replace("\r\n", "\n");
    // A target without its newline keeps the line's own newline, on both sides.
    let eol = if before.ends_with('\n') { "" } else { "\n" };
    structured_patch_hunks(
        &format!("{before}{eol}"),
        &format!("{after}{eol}"),
        4,
        Some(max_edit_length),
    )
}

/// `changedLines`.
fn changed_lines(hunks: &[StructuredPatchHunk]) -> usize {
    hunks
        .iter()
        .map(|hunk| {
            hunk.lines
                .iter()
                .filter(|line| line.starts_with('+') || line.starts_with('-'))
                .count()
        })
        .sum()
}

fn is_js_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `text.replace(/^@@ .* @@$/gm, "$&" + SNIPPET_LABEL)`.
fn label_snippet_hunks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let end = rest.find(is_js_line_terminator).unwrap_or(rest.len());
        let line = &rest[..end];
        out.push_str(line);
        if line.len() >= 6 && line.starts_with("@@ ") && line.ends_with(" @@") {
            out.push_str(SNIPPET_LABEL);
        }
        let Some(terminator) = rest[end..].chars().next() else {
            break;
        };
        out.push(terminator);
        rest = &rest[end + terminator.len_utf8()..];
    }
    out
}

struct Chunk {
    target: String,
    replacement: String,
    start_line: Option<u64>,
    end_line: Option<u64>,
}

/// `antigravityEditPatch`. Antigravity reports replacements as bare old/new snippets.
/// `StartLine` only starts the runtime's search range, so a chunk is placed at its unique match
/// in the pre-edit file within that range. All-unplaced chunks get hunks labeled as snippets; a
/// mix is omitted. `None` is the TS `undefined` (not an edit this preview handles, or no change).
///
/// Pass `read_pre_edit_file` only while the edit is pending, when the file still holds the old
/// text; it is called at most once.
pub fn antigravity_edit_patch(
    path: &str,
    raw_input: Option<&Value>,
    locations: Option<&Value>,
    read_pre_edit_file: Option<PreEditFileReader<'_>>,
) -> Option<AntigravityEditPatch> {
    let edit = decode_edit_input(raw_input)?;
    let announced = announced_line(locations);
    let listed = match edit {
        AntigravityEditInput::Chunks(chunks) => chunks,
        AntigravityEditInput::Single(chunk) => vec![chunk],
    };
    let single = listed.len() == 1;
    let chunks: Vec<Chunk> = listed
        .into_iter()
        .map(|chunk| Chunk {
            start_line: line_of(chunk.start_line.as_ref()).or(if single {
                announced
            } else {
                None
            }),
            end_line: line_of(chunk.end_line.as_ref()),
            target: chunk.target_content,
            replacement: chunk.replacement_content,
        })
        .collect();
    let text_size: usize = chunks
        .iter()
        .map(|chunk| chunk.target.encode_utf16().count() + chunk.replacement.encode_utf16().count())
        .sum();
    if text_size > EDIT_TEXT_BUDGET {
        return Some(AntigravityEditPatch::Omitted);
    }

    let mut file: Option<String> = None;
    let mut file_read = false;
    let mut budget = EDIT_DIFF_BUDGET;
    let mut placed: Vec<(u64, Vec<StructuredPatchHunk>)> = Vec::new();
    let mut snippets: Vec<StructuredPatchHunk> = Vec::new();
    for chunk in &chunks {
        // Whether a changed final line break, or a cleared line, splits, joins or removes lines
        // depends on what follows the match. Only a whole-line delete is certain.
        let target_ends_line = chunk.target.ends_with('\n');
        let uncertain = if chunk.replacement.is_empty() {
            !target_ends_line
        } else {
            target_ends_line != chunk.replacement.ends_with('\n')
        };
        if uncertain {
            return Some(AntigravityEditPatch::Omitted);
        }
        let Some(hunks) = snippet_hunks(&chunk.target, &chunk.replacement, budget) else {
            return Some(AntigravityEditPatch::Omitted);
        };
        // A change to the line ending alone leaves no LF hunk to show.
        if hunks.is_empty() && chunk.target != chunk.replacement {
            return Some(AntigravityEditPatch::Omitted);
        }
        let changed = changed_lines(&hunks);
        if changed > budget {
            return Some(AntigravityEditPatch::Omitted);
        }
        budget -= changed;
        let mut start = None;
        if let Some(read) = read_pre_edit_file {
            // Line numbers do not depend on CRLF, so search with LF on both sides.
            if !file_read {
                file = read(path).map(|text| text.replace("\r\n", "\n"));
            }
            file_read = true;
            start = unique_start_line(
                file.as_deref(),
                &chunk.target.replace("\r\n", "\n"),
                chunk.start_line.unwrap_or(1),
                chunk.end_line,
            );
        }
        match start {
            Some(start) => placed.push((start, hunks)),
            None => snippets.extend(hunks),
        }
    }
    // A placed hunk beside an unplaced one would still number the unplaced one from line 1.
    if !placed.is_empty() && !snippets.is_empty() {
        return Some(AntigravityEditPatch::Omitted);
    }
    placed.sort_by_key(|(start, _)| *start);
    let mut shift: i64 = 0;
    let mut placed_hunks = Vec::new();
    for (start, hunks) in placed {
        let offset = i64::try_from(start).unwrap_or(i64::MAX) - 1;
        for hunk in &hunks {
            placed_hunks.push(StructuredPatchHunk {
                old_start: hunk.old_start + offset,
                new_start: hunk.new_start + offset + shift,
                ..hunk.clone()
            });
        }
        for hunk in &hunks {
            shift += hunk.new_lines - hunk.old_lines;
        }
    }
    let section = |hunks: &[StructuredPatchHunk]| {
        if hunks.is_empty() {
            String::new()
        } else {
            format_patch(path, hunks)
        }
    };
    let patch = [
        section(&placed_hunks),
        label_snippet_hunks(&section(&snippets)),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join("\n");
    (!patch.is_empty()).then_some(AntigravityEditPatch::Patch(patch))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "antigravity_edit_patch_tests.rs"]
mod tests;
