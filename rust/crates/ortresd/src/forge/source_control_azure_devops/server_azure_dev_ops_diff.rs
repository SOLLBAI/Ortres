#![allow(dead_code)]

//! Azure DevOps file diff formatting, ported from
//! `packages/source-control-azure-devops/src/server/azureDevOpsDiff.ts`.

use ortres_shared::git_patch_path::quote_git_patch_path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AzureDevOpsDiffCursor {
    pub iteration_id: i64,
    pub file_index: i64,
}

pub const CURSOR_SEPARATOR: &str = ":";
pub const CURSOR_COMPONENT: &str = r"^\d+$";

pub fn format_azure_dev_ops_diff_cursor(cursor: &AzureDevOpsDiffCursor) -> String {
    format!(
        "{}{CURSOR_SEPARATOR}{}",
        cursor.iteration_id, cursor.file_index
    )
}

pub fn parse_azure_dev_ops_diff_cursor(raw: Option<&str>) -> Option<AzureDevOpsDiffCursor> {
    let raw = raw?;
    let parts: Vec<&str> = raw.split(CURSOR_SEPARATOR).collect();
    if parts.len() != 2 {
        return None;
    }
    let (iteration, file) = (parts[0], parts[1]);
    if iteration.is_empty()
        || file.is_empty()
        || !iteration.bytes().all(|byte| byte.is_ascii_digit())
        || !file.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let iteration_id = iteration.parse::<i64>().ok()?;
    let file_index = file.parse::<i64>().ok()?;
    if iteration_id <= 0 || !(0..=9_007_199_254_740_991).contains(&iteration_id) {
        return None;
    }
    if !(0..=9_007_199_254_740_991).contains(&file_index) {
        return None;
    }
    Some(AzureDevOpsDiffCursor {
        iteration_id,
        file_index,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsChangeEntry {
    pub path: String,
    pub old_path: String,
    pub change_kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsFileTexts {
    pub old_contents: String,
    pub new_contents: String,
    pub binary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsFilePatch {
    pub section: String,
    pub truncated: bool,
    pub abandoned: bool,
    pub edits: usize,
}

pub const MAX_FILE_BYTES: usize = 512 * 1024;
pub const PATCH_CONTEXT_LINES: usize = 3;
pub const MAX_FILE_DIFF_EDITS: usize = 2_000;
pub const MAX_FILE_DIFF_MILLIS: u64 = 2_000;
pub const MAX_DIFF_SLICE_EDITS: usize = 6_000;
pub const MAX_DIFF_SLICE_BYTES: usize = 256 * 1024;
pub const MAX_DIFF_SLICE_FILES: usize = 300;
pub const NO_NEWLINE_MARKER: &str = r"\ No newline at end of file";

fn content_lines(contents: &str) -> Vec<String> {
    if contents.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<String> = contents.split('\n').map(str::to_string).collect();
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

fn is_binary(contents: &str) -> bool {
    contents.contains('\0')
}

pub fn byte_length(contents: &str) -> usize {
    contents.len()
}

fn hunk_range(start: i64, lines: i64) -> String {
    if lines == 0 {
        return format!("{},0", start - 1);
    }
    if lines == 1 {
        return start.to_string();
    }
    format!("{start},{lines}")
}

fn patch_header(change: &AzureDevOpsChangeEntry) -> String {
    let old_side = quote_git_patch_path(&format!("a/{}", change.old_path));
    let new_side = quote_git_patch_path(&format!("b/{}", change.path));
    let mut lines = vec![format!("diff --git {old_side} {new_side}")];
    if change.change_kind == "new" {
        lines.push("new file mode 100644".to_string());
    }
    if change.change_kind == "deleted" {
        lines.push("deleted file mode 100644".to_string());
    }
    if change.change_kind == "rename-pure" || change.change_kind == "rename-changed" {
        lines.push(format!(
            "similarity index {}%",
            if change.change_kind == "rename-pure" {
                100
            } else {
                0
            }
        ));
        lines.push(format!(
            "rename from {}",
            quote_git_patch_path(&change.old_path)
        ));
        lines.push(format!("rename to {}", quote_git_patch_path(&change.path)));
    }
    lines.push(format!(
        "--- {}",
        if change.change_kind == "new" {
            "/dev/null".to_string()
        } else {
            old_side
        }
    ));
    lines.push(format!(
        "+++ {}",
        if change.change_kind == "deleted" {
            "/dev/null".to_string()
        } else {
            new_side
        }
    ));
    lines.join("\n")
}

fn replacement_section(header: &str, texts: &AzureDevOpsFileTexts) -> String {
    let old_lines = content_lines(&texts.old_contents);
    let new_lines = content_lines(&texts.new_contents);
    let no_newline = |contents: &str, lines: &[String]| -> Vec<&'static str> {
        if !lines.is_empty() && !contents.ends_with('\n') {
            vec![NO_NEWLINE_MARKER]
        } else {
            Vec::new()
        }
    };
    let mut out = vec![
        header.to_string(),
        format!(
            "@@ -{} +{} @@",
            hunk_range(1, old_lines.len() as i64),
            hunk_range(1, new_lines.len() as i64)
        ),
    ];
    out.extend(old_lines.iter().map(|line| format!("-{line}")));
    out.extend(
        no_newline(&texts.old_contents, &old_lines)
            .into_iter()
            .map(str::to_string),
    );
    out.extend(new_lines.iter().map(|line| format!("+{line}")));
    out.extend(
        no_newline(&texts.new_contents, &new_lines)
            .into_iter()
            .map(str::to_string),
    );
    out.push(String::new());
    out.join("\n")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EditOp {
    Equal(String),
    Delete(String),
    Insert(String),
}

fn myers_diff(old: &[String], new: &[String], max_edits: usize) -> Option<Vec<EditOp>> {
    let n = old.len() as i32;
    let m = new.len() as i32;
    if n == 0 && m == 0 {
        return Some(Vec::new());
    }
    let max_d = max_edits.min((n + m) as usize);
    let offset = max_d as i32;
    let mut v = vec![0i32; 2 * max_d + 1];
    let mut trace: Vec<Vec<i32>> = Vec::with_capacity(max_d + 1);
    let mut found_d: Option<i32> = None;
    'outer: for d in 0..=max_d as i32 {
        trace.push(v.clone());
        let mut k = -d;
        while k <= d {
            let index = (offset + k) as usize;
            let mut x = if k == -d || (k != d && v[index - 1] < v[index + 1]) {
                v[index + 1]
            } else {
                v[index - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && old[x as usize] == new[y as usize] {
                x += 1;
                y += 1;
            }
            v[index] = x;
            if x >= n && y >= m {
                found_d = Some(d);
                break 'outer;
            }
            k += 2;
        }
    }
    let d_final = found_d?;
    let mut ops: Vec<EditOp> = Vec::new();
    let mut x = n;
    let mut y = m;
    for d in (1..=d_final).rev() {
        let previous = &trace[d as usize];
        let k = x - y;
        let index = (offset + k) as usize;
        let previous_k = if k == -d || (k != d && previous[index - 1] < previous[index + 1]) {
            k + 1
        } else {
            k - 1
        };
        let previous_x = previous[(offset + previous_k) as usize];
        let previous_y = previous_x - previous_k;
        while x > previous_x && y > previous_y {
            x -= 1;
            y -= 1;
            ops.push(EditOp::Equal(old[x as usize].clone()));
        }
        if x == previous_x {
            y -= 1;
            ops.push(EditOp::Insert(new[y as usize].clone()));
        } else {
            x -= 1;
            ops.push(EditOp::Delete(old[x as usize].clone()));
        }
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        ops.push(EditOp::Equal(old[x as usize].clone()));
    }
    ops.reverse();
    let mut normalized = Vec::with_capacity(ops.len());
    let mut index = 0;
    while index < ops.len() {
        if matches!(ops[index], EditOp::Equal(_)) {
            normalized.push(ops[index].clone());
            index += 1;
            continue;
        }
        let mut deletes = Vec::new();
        let mut inserts = Vec::new();
        while index < ops.len() {
            match &ops[index] {
                EditOp::Equal(_) => break,
                EditOp::Delete(line) => deletes.push(line.clone()),
                EditOp::Insert(line) => inserts.push(line.clone()),
            }
            index += 1;
        }
        normalized.extend(deletes.into_iter().map(EditOp::Delete));
        normalized.extend(inserts.into_iter().map(EditOp::Insert));
    }
    Some(normalized)
}

struct AnnotatedOp {
    op: EditOp,
    old_before: i64,
    new_before: i64,
}

fn render_hunks(ops: &[EditOp]) -> (String, usize) {
    let mut annotated = Vec::with_capacity(ops.len());
    let mut old_position = 1i64;
    let mut new_position = 1i64;
    for op in ops {
        annotated.push(AnnotatedOp {
            op: op.clone(),
            old_before: old_position,
            new_before: new_position,
        });
        match op {
            EditOp::Equal(_) => {
                old_position += 1;
                new_position += 1;
            }
            EditOp::Delete(_) => old_position += 1,
            EditOp::Insert(_) => new_position += 1,
        }
    }
    let edits = annotated
        .iter()
        .filter(|entry| !matches!(entry.op, EditOp::Equal(_)))
        .count();
    let changed: Vec<usize> = annotated
        .iter()
        .enumerate()
        .filter(|(_, entry)| !matches!(entry.op, EditOp::Equal(_)))
        .map(|(index, _)| index)
        .collect();
    if changed.is_empty() {
        return (String::new(), 0);
    }
    let context = PATCH_CONTEXT_LINES;
    let mut intervals: Vec<(usize, usize)> = Vec::new();
    for index in changed {
        let start = index.saturating_sub(context);
        let end = (index + context + 1).min(annotated.len());
        match intervals.last_mut() {
            Some((_, last_end)) if start <= *last_end => {
                if end > *last_end {
                    *last_end = end;
                }
            }
            _ => intervals.push((start, end)),
        }
    }
    let hunks: Vec<String> = intervals
        .iter()
        .map(|(start, end)| {
            let slice = &annotated[*start..*end];
            let old_lines = slice
                .iter()
                .filter(|entry| !matches!(entry.op, EditOp::Insert(_)))
                .count() as i64;
            let new_lines = slice
                .iter()
                .filter(|entry| !matches!(entry.op, EditOp::Delete(_)))
                .count() as i64;
            let mut lines = vec![format!(
                "@@ -{} +{} @@",
                hunk_range(slice[0].old_before, old_lines),
                hunk_range(slice[0].new_before, new_lines)
            )];
            for entry in slice {
                match &entry.op {
                    EditOp::Equal(line) => lines.push(format!(" {line}")),
                    EditOp::Delete(line) => lines.push(format!("-{line}")),
                    EditOp::Insert(line) => lines.push(format!("+{line}")),
                }
            }
            lines.join("\n")
        })
        .collect();
    (hunks.join("\n"), edits)
}

pub fn azure_dev_ops_file_patch(
    change: &AzureDevOpsChangeEntry,
    texts: &AzureDevOpsFileTexts,
) -> AzureDevOpsFilePatch {
    let header = patch_header(change);
    if texts.binary || is_binary(&texts.old_contents) || is_binary(&texts.new_contents) {
        let old_side = quote_git_patch_path(&format!("a/{}", change.old_path));
        let new_side = quote_git_patch_path(&format!("b/{}", change.path));
        return AzureDevOpsFilePatch {
            section: format!("{header}\nBinary files {old_side} and {new_side} differ\n"),
            truncated: true,
            abandoned: false,
            edits: 0,
        };
    }
    if byte_length(&texts.old_contents) > MAX_FILE_BYTES
        || byte_length(&texts.new_contents) > MAX_FILE_BYTES
    {
        return AzureDevOpsFilePatch {
            section: format!("{header}\n"),
            truncated: true,
            abandoned: false,
            edits: 0,
        };
    }
    let created = texts.old_contents.is_empty() && !texts.new_contents.is_empty();
    let deleted = texts.new_contents.is_empty() && !texts.old_contents.is_empty();
    if created || deleted {
        let contents = if created {
            &texts.new_contents
        } else {
            &texts.old_contents
        };
        let lines = content_lines(contents);
        if byte_length(contents) + lines.len() > MAX_FILE_BYTES {
            return AzureDevOpsFilePatch {
                section: format!("{header}\n"),
                truncated: true,
                abandoned: false,
                edits: lines.len(),
            };
        }
        let section = replacement_section(&header, texts);
        if byte_length(&section) > MAX_FILE_BYTES {
            return AzureDevOpsFilePatch {
                section: format!("{header}\n"),
                truncated: true,
                abandoned: false,
                edits: lines.len(),
            };
        }
        return AzureDevOpsFilePatch {
            section,
            truncated: false,
            abandoned: false,
            edits: lines.len(),
        };
    }
    let old_lines = content_lines(&texts.old_contents);
    let new_lines = content_lines(&texts.new_contents);
    let Some(ops) = myers_diff(&old_lines, &new_lines, MAX_FILE_DIFF_EDITS) else {
        return AzureDevOpsFilePatch {
            section: format!("{header}\n"),
            truncated: true,
            abandoned: true,
            edits: MAX_FILE_DIFF_EDITS,
        };
    };
    let (hunks, edits) = render_hunks(&ops);
    let section = if hunks.is_empty() {
        format!("{header}\n")
    } else {
        format!("{header}\n{hunks}\n")
    };
    if byte_length(&section) > MAX_FILE_BYTES {
        return AzureDevOpsFilePatch {
            section: format!("{header}\n"),
            truncated: true,
            abandoned: false,
            edits,
        };
    }
    AzureDevOpsFilePatch {
        section,
        truncated: false,
        abandoned: false,
        edits,
    }
}

pub fn azure_dev_ops_unreadable_file_patch(
    change: &AzureDevOpsChangeEntry,
) -> AzureDevOpsFilePatch {
    AzureDevOpsFilePatch {
        section: format!("{}\n", patch_header(change)),
        truncated: true,
        abandoned: false,
        edits: 0,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn change(path: &str, old_path: &str, change_kind: &str) -> AzureDevOpsChangeEntry {
        AzureDevOpsChangeEntry {
            path: path.to_string(),
            old_path: old_path.to_string(),
            change_kind: change_kind.to_string(),
        }
    }

    fn readme() -> AzureDevOpsChangeEntry {
        change("README.md", "README.md", "change")
    }

    fn texts(old_contents: &str, new_contents: &str, binary: bool) -> AzureDevOpsFileTexts {
        AzureDevOpsFileTexts {
            old_contents: old_contents.to_string(),
            new_contents: new_contents.to_string(),
            binary,
        }
    }

    #[test]
    fn writes_a_changed_file_as_the_unified_patch_every_diff_viewer_already_reads() {
        let patch = azure_dev_ops_file_patch(
            &readme(),
            &texts("one\ntwo\nthree\n", "one\ntwo again\nthree\n", false),
        );
        assert!(!patch.truncated);
        assert_eq!(
            patch.section,
            [
                "diff --git a/README.md b/README.md",
                "--- a/README.md",
                "+++ b/README.md",
                "@@ -1,3 +1,3 @@",
                " one",
                "-two",
                "+two again",
                " three",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn names_the_side_a_deleted_file_no_longer_has_as_dev_null() {
        let patch = azure_dev_ops_file_patch(
            &change("OLD.md", "OLD.md", "deleted"),
            &texts("gone\n", "", false),
        );
        assert!(patch.section.contains("deleted file mode 100644"));
        assert!(patch.section.contains("--- a/OLD.md"));
        assert!(patch.section.contains("+++ /dev/null"));
        assert!(patch.section.contains("@@ -1 +0,0 @@"));
        assert!(patch.section.contains("-gone"));
    }

    #[test]
    fn keeps_the_carriage_returns_of_a_file_with_windows_line_endings() {
        let patch = azure_dev_ops_file_patch(
            &readme(),
            &texts("one\r\ntwo\r\n", "one\r\ntwo again\r\n", false),
        );
        assert!(patch.section.contains("-two\r"));
        assert!(patch.section.contains("+two again\r"));
    }

    #[test]
    fn keeps_a_file_that_only_moved_which_has_no_hunks_to_give() {
        let patch = azure_dev_ops_file_patch(
            &change("docs/new.md", "docs/old.md", "rename-pure"),
            &texts("same\n", "same\n", false),
        );
        assert!(!patch.truncated);
        assert_eq!(
            patch.section,
            [
                "diff --git a/docs/old.md b/docs/new.md",
                "similarity index 100%",
                "rename from docs/old.md",
                "rename to docs/new.md",
                "--- a/docs/old.md",
                "+++ b/docs/new.md",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn reports_a_binary_file_as_changed_rather_than_spelling_it_out() {
        let patch = azure_dev_ops_file_patch(
            &change("logo.png", "logo.png", "change"),
            &texts("PNG\0old", "PNG\0new", false),
        );
        assert!(patch.truncated);
        assert!(
            patch
                .section
                .contains("Binary files a/logo.png and b/logo.png differ")
        );
    }

    #[test]
    fn takes_the_hosts_word_that_a_file_is_binary_whatever_its_bytes_look_like() {
        let patch = azure_dev_ops_file_patch(
            &change("logo.png", "logo.png", "change"),
            &texts("b2xk", "bmV3", true),
        );
        assert!(patch.truncated);
        assert!(
            patch
                .section
                .contains("Binary files a/logo.png and b/logo.png differ")
        );
    }

    #[test]
    fn counts_an_overlong_file_in_bytes_rather_than_in_characters() {
        let patch = azure_dev_ops_file_patch(
            &change("notes.md", "notes.md", "change"),
            &texts(
                &"\u{4e00}".repeat(200_000),
                &"\u{4e8c}".repeat(200_000),
                false,
            ),
        );
        assert!(patch.truncated);
        assert_eq!(
            patch.section,
            [
                "diff --git a/notes.md b/notes.md",
                "--- a/notes.md",
                "+++ b/notes.md",
                ""
            ]
            .join("\n")
        );
    }

    #[test]
    fn lists_a_file_too_far_apart_to_diff_without_its_hunks() {
        let lines = |prefix: &str| {
            (0..MAX_FILE_DIFF_EDITS)
                .map(|line| format!("{prefix} {line}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let patch = azure_dev_ops_file_patch(
            &change("generated.ts", "generated.ts", "change"),
            &texts(
                &format!("{}\n", lines("old")),
                &format!("{}\n", lines("new")),
                false,
            ),
        );
        assert!(patch.truncated);
        assert!(patch.abandoned);
        assert_eq!(
            patch.section,
            [
                "diff --git a/generated.ts b/generated.ts",
                "--- a/generated.ts",
                "+++ b/generated.ts",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn keeps_a_wholly_new_file_too_heavy_to_write_out_listed_without_its_hunks() {
        let contents = format!(
            "{}\n",
            (0..200_000).map(|_| "x").collect::<Vec<_>>().join("\n")
        );
        let patch = azure_dev_ops_file_patch(
            &change("bundle.min.js", "bundle.min.js", "new"),
            &texts("", &contents, false),
        );
        assert!(byte_length(&contents) < 512 * 1024);
        assert!(patch.truncated);
        assert!(!patch.abandoned);
        assert_eq!(patch.edits, 200_000);
        assert_eq!(
            patch.section,
            [
                "diff --git a/bundle.min.js b/bundle.min.js",
                "new file mode 100644",
                "--- /dev/null",
                "+++ b/bundle.min.js",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn gives_an_empty_new_file_no_hunk_to_read() {
        let patch = azure_dev_ops_file_patch(
            &change("EMPTY.md", "EMPTY.md", "new"),
            &texts("", "", false),
        );
        assert_eq!(patch.edits, 0);
        assert!(!patch.section.contains("@@"));
    }

    #[test]
    fn marks_a_wholly_new_file_whose_last_line_has_no_newline_after_it() {
        let patch = azure_dev_ops_file_patch(
            &change("NOTES.md", "NOTES.md", "new"),
            &texts("", "one\ntwo", false),
        );
        assert_eq!(
            patch.section,
            [
                "diff --git a/NOTES.md b/NOTES.md",
                "new file mode 100644",
                "--- /dev/null",
                "+++ b/NOTES.md",
                "@@ -0,0 +1,2 @@",
                "+one",
                "+two",
                r"\ No newline at end of file",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn quotes_the_names_a_rename_states_which_carry_no_side_letter() {
        let patch = azure_dev_ops_file_patch(
            &change("docs/new\tname.md", "docs/old\tname.md", "rename-pure"),
            &texts("same\n", "same\n", false),
        );
        assert_eq!(
            patch.section,
            [
                r#"diff --git "a/docs/old\tname.md" "b/docs/new\tname.md""#,
                "similarity index 100%",
                r#"rename from "docs/old\tname.md""#,
                r#"rename to "docs/new\tname.md""#,
                r#"--- "a/docs/old\tname.md""#,
                r#"+++ "b/docs/new\tname.md""#,
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn hands_a_reader_of_the_header_back_the_name_azure_gave() {
        let path = "every\t\n\"kind\"\\of.md";
        let patch = azure_dev_ops_file_patch(
            &change(path, path, "change"),
            &texts("one\n", "two\n", false),
        );
        let lines: Vec<&str> = patch.section.split('\n').collect();
        let header = lines[0];
        let old_line = lines[1];
        let new_line = lines[2];
        assert!(!header.contains('\t'));
        assert_eq!(
            ortres_shared::git_patch_path::unquote_git_patch_path(&old_line[4..]),
            format!("a/{path}")
        );
        assert_eq!(
            ortres_shared::git_patch_path::unquote_git_patch_path(&new_line[4..]),
            format!("b/{path}")
        );
    }

    #[test]
    fn reads_anything_it_did_not_write_as_no_position_at_all() {
        for raw in [
            None,
            Some(""),
            Some("abc"),
            Some("1"),
            Some("0:4"),
            Some("1:-2"),
            Some("1:2:3"),
        ] {
            assert_eq!(parse_azure_dev_ops_diff_cursor(raw), None);
        }
        let cursor = AzureDevOpsDiffCursor {
            iteration_id: 1,
            file_index: 2,
        };
        assert_eq!(format_azure_dev_ops_diff_cursor(&cursor), "1:2");
        assert_eq!(parse_azure_dev_ops_diff_cursor(Some("1:2")), Some(cursor));
    }
}
