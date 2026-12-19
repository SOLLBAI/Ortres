#![allow(dead_code)]
//! Port of `packages/source-control-core/src/server/diffFileRevisions.ts`.

use ortres_shared::diff_cut_lines::cut_line_note;
use ortres_shared::git_patch_path::unquote_git_patch_path;

const ENTRY: &str = "diff --git ";
const QUOTE: char = '"';

/// `Entry`: the header state of one file in a patch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Entry {
    old_path: Option<String>,
    new_path: Option<String>,
    deleted: bool,
    revision: Option<String>,
    /// After the first hunk, content can resemble file headers.
    in_body: bool,
}

/// `quotedEnd`: index of the closing quote, honoring backslash escapes. `None` is TS `-1`.
fn quoted_end(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    let mut at = 1usize;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => return Some(at),
            _ => at += 1,
        }
    }
    None
}

/// Git terminates names with a literal tab and escapes tabs within names. `sidePath`.
fn side_path(rest: &str, prefix: &str) -> Option<String> {
    let tab = rest.find('\t');
    let token = match tab {
        Some(index) => &rest[..index],
        None => rest,
    };
    if token == "/dev/null" {
        return None;
    }
    let path = unquote_git_patch_path(token);
    Some(match path.strip_prefix(prefix) {
        Some(stripped) => stripped.to_string(),
        None => path,
    })
}

/// `headerSide`.
fn header_side(token: &str, prefix: &str) -> Option<String> {
    let path = unquote_git_patch_path(token);
    path.strip_prefix(prefix).map(str::to_string)
}

/// Match equal sides for ambiguous unquoted paths; renames state paths separately. `headerPaths`.
fn header_paths(rest: &str) -> (Option<String>, Option<String>) {
    let none = (None, None);
    if rest.starts_with(QUOTE) {
        let Some(end) = quoted_end(rest) else {
            return none;
        };
        if !rest[end + 1..].starts_with(' ') {
            return none;
        }
        return (
            header_side(&rest[..=end], "a/"),
            header_side(&rest[end + 2..], "b/"),
        );
    }
    if rest.ends_with(QUOTE) {
        let Some(opens) = rest.find(QUOTE) else {
            return none;
        };
        if opens < 1 || !rest[..opens].ends_with(' ') {
            return none;
        }
        return (
            header_side(&rest[..opens - 1], "a/"),
            header_side(&rest[opens..], "b/"),
        );
    }
    if !rest.starts_with("a/") {
        return none;
    }
    let mut splits: Vec<usize> = Vec::new();
    let mut search = 0usize;
    while let Some(found) = rest[search..].find(" b/") {
        let at = search + found;
        splits.push(at);
        search = at + 1;
    }
    let chosen = splits
        .iter()
        .copied()
        .find(|&at| {
            let left = if at >= 2 { &rest[2..at] } else { "" };
            left == &rest[at + 3..]
        })
        .or_else(|| {
            if splits.len() == 1 {
                Some(splits[0])
            } else {
                None
            }
        });
    match chosen {
        None => none,
        Some(at) => {
            let left = if at >= 2 { &rest[2..at] } else { "" };
            (Some(left.to_string()), Some(rest[at + 3..].to_string()))
        }
    }
}

/// `headRevision`.
fn head_revision(rest: &str) -> Option<String> {
    let gap = rest.find("..")?;
    let after = &rest[gap + 2..];
    let head = match after.find(' ') {
        Some(end) => &after[..end],
        None => after,
    };
    if head.is_empty() {
        None
    } else {
        Some(head.to_string())
    }
}

/// `parseEntries`: every `diff --git` entry's paths, deletion flag and index-line revision.
fn parse_entries(patch: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut entry: Option<Entry> = None;
    let close = |entries: &mut Vec<Entry>, entry: &mut Option<Entry>| {
        if let Some(closed) = entry.take() {
            entries.push(closed);
        }
    };
    for line in patch.split('\n') {
        if let Some(rest) = line.strip_prefix(ENTRY) {
            close(&mut entries, &mut entry);
            let (old_path, new_path) = header_paths(rest);
            entry = Some(Entry {
                old_path,
                new_path,
                deleted: false,
                revision: None,
                in_body: false,
            });
            continue;
        }
        let Some(current) = entry.as_mut() else {
            continue;
        };
        if current.in_body {
            continue;
        }
        if line.starts_with("@@") {
            current.in_body = true;
        } else if let Some(rest) = line.strip_prefix("index ") {
            current.revision = head_revision(rest);
        } else if line.starts_with("deleted file mode") {
            current.deleted = true;
        } else if let Some(rest) = line.strip_prefix("rename from ") {
            current.old_path = Some(unquote_git_patch_path(rest));
        } else if let Some(rest) = line.strip_prefix("rename to ") {
            current.new_path = Some(unquote_git_patch_path(rest));
        } else if let Some(rest) = line.strip_prefix("--- ") {
            current.old_path = side_path(rest, "a/");
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            let side = side_path(rest, "b/");
            current.new_path = side.clone();
            if side.is_none() {
                current.deleted = true;
            }
        }
    }
    close(&mut entries, &mut entry);
    entries
}

/// `parseDiffFileRevisions`: head blob IDs by head path (old path for deletions); files without
/// index lines are omitted. The ordered pairs keep the TS `Map`'s insertion order and update-in-
/// place behavior.
pub fn parse_diff_file_revisions(patch: &str) -> Vec<(String, String)> {
    let mut revisions: Vec<(String, String)> = Vec::new();
    for entry in parse_entries(patch) {
        let path = if entry.deleted {
            entry.old_path
        } else {
            entry.new_path.or(entry.old_path)
        };
        if let (Some(path), Some(revision)) = (path, entry.revision)
            && !path.is_empty()
        {
            match revisions.iter_mut().find(|(existing, _)| *existing == path) {
                Some((_, existing_revision)) => *existing_revision = revision,
                None => revisions.push((path, revision)),
            }
        }
    }
    revisions
}

/// `parseDiffFilePaths`: `(oldPath, newPath)` for each entry that names at least one side.
pub fn parse_diff_file_paths(patch: &str) -> Vec<(Option<String>, Option<String>)> {
    parse_entries(patch)
        .into_iter()
        .filter_map(|entry| {
            if entry.old_path.is_none() && entry.new_path.is_none() {
                None
            } else {
                Some((entry.old_path, entry.new_path))
            }
        })
        .collect()
}

/// `nextEntry`: where the next `diff --git ` line starts, or `None` (`-1`).
fn next_entry(patch: &str, from: usize) -> Option<usize> {
    let needle = format!("\n{ENTRY}");
    patch[from..].find(&needle).map(|found| from + found + 1)
}

/// `diffFileSection`: the one file's section of a multi-file patch, or `None` when no section
/// names `path`.
pub fn diff_file_section(patch: &str, path: &str) -> Option<String> {
    let mut start = if patch.starts_with(ENTRY) {
        Some(0)
    } else {
        next_entry(patch, 0)
    };
    while let Some(section_start) = start {
        let end = next_entry(patch, section_start);
        let section = match end {
            Some(end) => &patch[section_start..end],
            None => &patch[section_start..],
        };
        // Only the header names the file; hunks can be megabytes.
        let header = match section.find("\n@@") {
            Some(hunk) => &section[..hunk],
            None => section,
        };
        if let Some(entry) = parse_entries(header).into_iter().next() {
            let entry_path = entry.new_path.or(entry.old_path);
            if entry_path.as_deref() == Some(path) {
                return Some(section.to_string());
            }
        }
        start = end;
    }
    None
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn utf16_prefix(text: &str, max_chars: usize) -> String {
    if utf16_len(text) <= max_chars {
        return text.to_string();
    }
    let units: Vec<u16> = text.encode_utf16().take(max_chars).collect();
    String::from_utf16_lossy(&units)
}

/// `truncateLongDiffLines`: cuts hunk lines past `maxLength` (UTF-16 code units, like JS string
/// lengths) and says how much was cut; headers stay whole.
pub fn truncate_long_diff_lines(patch: &str, max_length: usize) -> String {
    let mut in_body = false;
    patch
        .split('\n')
        .map(|line| {
            if line.starts_with(ENTRY) {
                in_body = false;
            } else if line.starts_with("@@") {
                in_body = true;
            }
            let length = utf16_len(line);
            if !in_body || length <= max_length + 1 {
                return line.to_string();
            }
            let omitted = length - 1 - max_length;
            format!(
                "{}{}",
                utf16_prefix(line, max_length + 1),
                cut_line_note(omitted as u64)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn patch_of(lines: &[&str]) -> String {
        format!("{}\n", lines.join("\n"))
    }

    fn revisions_of(patch: &str) -> Vec<(String, String)> {
        parse_diff_file_revisions(patch)
    }

    fn pair(path: &str, revision: &str) -> (String, String) {
        (path.to_string(), revision.to_string())
    }

    // ---- ported TS cases: parseDiffFileRevisions ----

    #[test]
    fn reads_the_head_id_of_a_changed_file_off_its_index_line() {
        let revisions = revisions_of(&patch_of(&[
            "diff --git a/src/a.ts b/src/a.ts",
            "index 7f2aa0ab6..b4a2a7c9a 100644",
            "--- a/src/a.ts",
            "+++ b/src/a.ts",
            "@@ -1 +1 @@",
            "-a",
            "+b",
        ]));
        assert_eq!(revisions, vec![pair("src/a.ts", "b4a2a7c9a")]);
    }

    #[test]
    fn names_a_deletion_by_the_path_it_had_which_is_the_one_still_on_screen() {
        let revisions = revisions_of(&patch_of(&[
            "diff --git a/gone.ts b/gone.ts",
            "deleted file mode 100644",
            "index 1111111..0000000",
            "--- a/gone.ts",
            "+++ /dev/null",
            "@@ -1 +0,0 @@",
            "-x",
        ]));
        assert_eq!(revisions, vec![pair("gone.ts", "0000000")]);
    }

    #[test]
    fn names_a_rename_by_where_it_moved_to() {
        let revisions = revisions_of(&patch_of(&[
            "diff --git a/old.ts b/new.ts",
            "similarity index 90%",
            "rename from old.ts",
            "rename to new.ts",
            "index 2222222..3333333 100644",
            "--- a/old.ts",
            "+++ b/new.ts",
            "@@ -1 +1 @@",
            "-a",
            "+b",
        ]));
        assert_eq!(revisions, vec![pair("new.ts", "3333333")]);
    }

    #[test]
    fn names_a_rename_that_changed_nothing_which_states_no_paths_of_its_own() {
        let revisions = revisions_of(&patch_of(&[
            "diff --git a/old.ts b/new.ts",
            "similarity index 100%",
            "rename from old.ts",
            "rename to new.ts",
            "index 2222222..2222222 100644",
        ]));
        assert_eq!(revisions, vec![pair("new.ts", "2222222")]);
    }

    #[test]
    fn keeps_a_leading_u_feff_in_a_quoted_renames_revision_key() {
        let revisions = revisions_of(&patch_of(&[
            r#"diff --git a/old.txt "b/\357\273\277note.txt""#,
            "similarity index 100%",
            "rename from old.txt",
            r#"rename to "\357\273\277note.txt""#,
            "index 2222222..2222222 100644",
        ]));
        assert_eq!(revisions, vec![pair("\u{feff}note.txt", "2222222")]);
    }

    #[test]
    fn leaves_out_a_file_bitbucket_excluded_which_it_gives_no_index_line_for() {
        let revisions = revisions_of(&patch_of(&[
            "diff --git a/package.json b/package.json",
            "index 7f2aa0ab6..b4a2a7c9a 100644",
            "--- a/package.json",
            "+++ b/package.json",
            "@@ -1 +1 @@",
            r#"-  "x": "1""#,
            r#"+  "x": "2""#,
            "diff --git a/yarn.lock b/yarn.lock",
            r#"File excluded by pattern "yarn.lock""#,
        ]));
        assert_eq!(revisions, vec![pair("package.json", "b4a2a7c9a")]);
    }

    #[test]
    fn stops_reading_headers_at_the_first_hunk_so_content_cannot_pose_as_one() {
        let revisions = revisions_of(&patch_of(&[
            "diff --git a/notes.md b/notes.md",
            "index aaaaaaa..bbbbbbb 100644",
            "--- a/notes.md",
            "+++ b/notes.md",
            "@@ -1,2 +1,2 @@",
            "--- a/decoy.ts",
            "+++ b/decoy.ts",
            "+index ccccccc..ddddddd 100644",
        ]));
        assert_eq!(revisions, vec![pair("notes.md", "bbbbbbb")]);
    }

    #[test]
    fn splits_a_header_whose_paths_contain_the_separator_by_the_sides_agreeing() {
        let revisions = revisions_of(&patch_of(&[
            "diff --git a/one b/two.ts b/one b/two.ts",
            "index eeeeeee..fffffff 100644",
            "@@ -1 +1 @@",
        ]));
        assert_eq!(revisions, vec![pair("one b/two.ts", "fffffff")]);
    }

    #[test]
    fn reads_a_name_git_had_to_quote_here_one_holding_a_tab() {
        let revisions = revisions_of(&patch_of(&[
            r#"diff --git "a/we\tird.ts" "b/we\tird.ts""#,
            "index 4444444..5555555 100644",
            r#"--- "a/we\tird.ts""#,
            r#"+++ "b/we\tird.ts""#,
            "@@ -1 +1 @@",
            "-a",
            "+b",
        ]));
        assert_eq!(revisions, vec![pair("we\tird.ts", "5555555")]);
    }

    #[test]
    fn rejoins_the_octal_bytes_git_writes_for_a_name_outside_ascii() {
        let revisions = revisions_of(&patch_of(&[
            r#"diff --git "a/caf\303\251/r\303\251sum\303\251.ts" "b/caf\303\251/r\303\251sum\303\251.ts""#,
            "index 6666666..7777777 100644",
            "@@ -1 +1 @@",
        ]));
        assert_eq!(revisions, vec![pair("café/résumé.ts", "7777777")]);
    }

    #[test]
    fn splits_a_rename_header_where_git_quoted_only_the_side_that_needed_it() {
        let revisions = revisions_of(&patch_of(&[
            r#"diff --git a/old.ts "b/new\tname.ts""#,
            "similarity index 90%",
            "rename from old.ts",
            r#"rename to "new\tname.ts""#,
            "index 8888888..9999999 100644",
            "--- a/old.ts",
            r#"+++ "b/new\tname.ts""#,
            "@@ -1 +1 @@",
            "-a",
            "+b",
        ]));
        assert_eq!(revisions, vec![pair("new\tname.ts", "9999999")]);
    }

    #[test]
    fn keeps_a_character_from_outside_the_basic_plane_that_git_left_unescaped() {
        let revisions = revisions_of(&patch_of(&[
            "diff --git \"a/we\\tird-\u{1f680}.ts\" \"b/we\\tird-\u{1f680}.ts\"",
            "index aaaaaaa..bbbbbbb 100644",
            "@@ -1 +1 @@",
        ]));
        assert_eq!(revisions, vec![pair("we\tird-\u{1f680}.ts", "bbbbbbb")]);
    }

    #[test]
    fn drops_the_tab_git_ends_a_name_holding_a_space_with() {
        let revisions = revisions_of(&patch_of(&[
            "diff --git a/with space.txt b/with space.txt",
            "index 1111111..6178079 100644",
            "--- a/with space.txt\t",
            "+++ b/with space.txt\t",
            "@@ -1 +1 @@",
            "-a",
            "+b",
        ]));
        assert_eq!(revisions, vec![pair("with space.txt", "6178079")]);
    }

    #[test]
    fn drops_the_timestamp_other_producers_of_the_format_write_past_that_tab() {
        let revisions = revisions_of(&patch_of(&[
            "diff --git a/stamped.ts b/stamped.ts",
            "index 4444444..5555555 100644",
            "--- a/stamped.ts\t2024-01-01 00:00:00.000000000 +0000",
            "+++ b/stamped.ts\t2024-01-02 00:00:00.000000000 +0000",
            "@@ -1 +1 @@",
            "-a",
            "+b",
        ]));
        assert_eq!(revisions, vec![pair("stamped.ts", "5555555")]);
    }

    // ---- ported TS cases: parseDiffFilePaths ----

    #[test]
    fn names_both_sides_of_each_file_with_no_side_for_an_added_or_deleted_one() {
        let patch = [
            "diff --git a/src/a.ts b/src/a.ts",
            "--- a/src/a.ts",
            "+++ b/src/a.ts",
            "@@ -1 +1 @@",
            "--- a/not/a/header.ts",
            "diff --git a/added.md b/added.md",
            "new file mode 100644",
            "--- /dev/null",
            "+++ b/added.md",
            "diff --git a/gone.md b/gone.md",
            "deleted file mode 100644",
            "--- a/gone.md",
            "+++ /dev/null",
            r#"diff --git "a/tab\tname" b/moved.ts"#,
            r#"rename from "tab\tname""#,
            "rename to moved.ts",
            "",
        ]
        .join("\n");
        let paths = parse_diff_file_paths(&patch);
        assert_eq!(
            paths,
            vec![
                (Some("src/a.ts".to_string()), Some("src/a.ts".to_string())),
                (None, Some("added.md".to_string())),
                (Some("gone.md".to_string()), None),
                (Some("tab\tname".to_string()), Some("moved.ts".to_string())),
            ]
        );
    }

    // ---- ported TS cases: diffFileSection ----

    #[test]
    fn picks_a_file_by_where_it_ends_up_so_a_swapped_rename_is_not_read_as_its_partner() {
        let a_to_b = patch_of(&[
            "diff --git a/a.ts b/b.ts",
            "rename from a.ts",
            "rename to b.ts",
        ]);
        let b_to_a = patch_of(&[
            "diff --git a/b.ts b/a.ts",
            "rename from b.ts",
            "rename to a.ts",
        ]);
        let gone = patch_of(&[
            "diff --git a/gone.ts b/gone.ts",
            "deleted file mode 100644",
            "--- a/gone.ts",
            "+++ /dev/null",
        ]);
        let patch = format!("{a_to_b}{b_to_a}{gone}");
        assert_eq!(diff_file_section(&patch, "a.ts"), Some(b_to_a));
        assert_eq!(diff_file_section(&patch, "gone.ts"), Some(gone));
    }

    // ---- branch tests ----

    #[test]
    fn diff_file_section_finds_sections_without_leading_entry_or_matching_path() {
        let patch = "preamble\ndiff --git a/a.ts b/a.ts\nindex 1..2 100644\n@@ -1 +1 @@\n";
        assert_eq!(
            diff_file_section(patch, "a.ts"),
            Some("diff --git a/a.ts b/a.ts\nindex 1..2 100644\n@@ -1 +1 @@\n".to_string())
        );
        assert_eq!(diff_file_section(patch, "missing.ts"), None);
        assert_eq!(diff_file_section("no entries here\n", "a.ts"), None);
        assert_eq!(diff_file_section("", "a.ts"), None);
    }

    #[test]
    fn revision_map_updates_duplicate_paths_in_place_and_skips_empty_paths() {
        let patch = patch_of(&[
            "diff --git a/same.ts b/same.ts",
            "index 1..2 100644",
            "diff --git a/same.ts b/same.ts",
            "index 2..3 100644",
            "diff --git a/empty b/empty",
            "index 4..5 100644",
            "+++ /dev/null",
            "--- /dev/null",
        ]);
        assert_eq!(revisions_of(&patch), vec![pair("same.ts", "3")]);
    }

    #[test]
    fn head_revision_requires_a_dot_dot_and_nonempty_head() {
        assert_eq!(
            head_revision("7f2aa0ab6..b4a2a7c9a 100644"),
            Some("b4a2a7c9a".to_string())
        );
        assert_eq!(
            head_revision("1111111..0000000"),
            Some("0000000".to_string())
        );
        assert_eq!(head_revision("7f2aa0ab6"), None);
        assert_eq!(head_revision("1111111.. 100644"), None);
    }

    #[test]
    fn header_paths_handle_quotes_without_closing_space_or_prefix() {
        assert_eq!(
            header_paths(r#""a/x.ts" "b/y.ts""#),
            (Some("x.ts".to_string()), Some("y.ts".to_string()))
        );
        assert_eq!(header_paths(r#""a/x.ts""#), (None, None));
        assert_eq!(
            header_paths(r#""a/x.ts" "b/y.ts"#),
            (Some("x.ts".to_string()), None)
        );
        assert_eq!(
            header_paths(r#""a/x\"y.ts" "b/z.ts""#),
            (Some("x\"y.ts".to_string()), Some("z.ts".to_string()))
        );
        assert_eq!(
            header_paths(r#"a/x.ts "b/y.ts""#),
            (Some("x.ts".to_string()), Some("y.ts".to_string()))
        );
        assert_eq!(
            header_paths(r#"a/old.ts "b/new name.ts""#),
            (Some("old.ts".to_string()), Some("new name.ts".to_string()))
        );
        assert_eq!(header_paths(r#"x/a.ts"#), (None, None));
        assert_eq!(header_paths(r#"a/x.ts "b/y.ts" "#), (None, None));
        assert_eq!(
            header_paths("a/x.ts b/y.ts"),
            (Some("x.ts".to_string()), Some("y.ts".to_string()))
        );
        assert_eq!(header_paths("a/x.ts b/y.ts b/z.ts"), (None, None));
    }

    #[test]
    fn quoted_end_skips_escaped_characters_and_reports_missing_quotes() {
        assert_eq!(quoted_end(r#""a\"b" rest"#), Some(5));
        assert_eq!(quoted_end(r#""abc"#), None);
        assert_eq!(quoted_end(r#""abc\"#), None);
    }

    #[test]
    fn truncate_long_diff_lines_keeps_headers_and_long_enough_hunk_lines() {
        let patch = patch_of(&[
            "diff --git a/a.ts b/a.ts",
            "--- a/a.ts",
            "+++ b/a.ts",
            "@@ -1 +1 @@",
            "+1234567890",
            "+short",
            "diff --git a/b.ts b/b.ts",
            "index 1234567890..1234567890 100644",
            "@@ -1 +1 @@",
        ]);
        assert_eq!(truncate_long_diff_lines(&patch, 20), patch);

        let cut_hunk_header = format!("@@ -1 {}", cut_line_note(5));
        let cut_line = format!("+12345{}", cut_line_note(5));
        let expected = patch_of(&[
            "diff --git a/a.ts b/a.ts",
            "--- a/a.ts",
            "+++ b/a.ts",
            &cut_hunk_header,
            &cut_line,
            "+short",
            "diff --git a/b.ts b/b.ts",
            "index 1234567890..1234567890 100644",
            &cut_hunk_header,
        ]);
        assert_eq!(truncate_long_diff_lines(&patch, 5), expected);
    }

    #[test]
    fn truncate_long_diff_lines_measures_utf16_length_like_js_and_cuts_long_hunk_headers() {
        let patch = "diff --git a/a.ts b/a.ts\n@@ -1 +1 @@\n+🚀x\n";
        // "+🚀x" is 4 UTF-16 units but only 3 characters; the limit is maxLength + 1 = 3 units.
        let hunk_header = "@@ -1 +1 @@";
        let expected = format!(
            "diff --git a/a.ts b/a.ts\n{}{}\n+🚀{}\n",
            utf16_prefix(hunk_header, 3),
            cut_line_note(utf16_len(hunk_header) as u64 - 1 - 2),
            cut_line_note(1)
        );
        assert_eq!(truncate_long_diff_lines(patch, 2), expected);

        let long_header = format!("@@ {}", "x".repeat(20));
        let header_patch = format!("diff --git a/a.ts b/a.ts\n{long_header}\n");
        let expected_header = format!(
            "diff --git a/a.ts b/a.ts\n{}{}\n",
            utf16_prefix(&long_header, 4),
            cut_line_note(utf16_len(&long_header) as u64 - 4)
        );
        assert_eq!(truncate_long_diff_lines(&header_patch, 3), expected_header);
    }
}
