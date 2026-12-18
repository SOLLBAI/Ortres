#![allow(dead_code)]

//! Port of `apps/server/src/project/gitCloneProgress.ts`: parse Git clone progress lines
//! and Git LFS download lines.

#[derive(Debug, Clone, PartialEq)]
pub struct GitCloneProgressLine {
    pub stage: String,
    pub percent: Option<f64>,
    pub detail: Option<String>,
}

pub const STAGE_PREFIXES: [(&str, &str); 8] = [
    ("remote: Enumerating objects", "counting"),
    ("remote: Counting objects", "counting"),
    ("remote: Compressing objects", "counting"),
    ("Receiving objects", "receiving"),
    ("Resolving deltas", "resolving"),
    ("Updating files", "checkout"),
    ("Checking out files", "checkout"),
    ("Filtering content", "checkout"),
];

pub const PERCENT: &str = r":\s+(\d+)%\s+\((\d+)\/(\d+)\)(.*)$";
pub const DONE_SUFFIX: &str = ", done.";

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000D}'
            | ' '
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_whitespace)
}

fn js_trim_end(value: &str) -> &str {
    value.trim_end_matches(is_js_whitespace)
}

fn skip_js_whitespace(value: &str, mut index: usize) -> usize {
    while let Some(character) = value.get(index..).and_then(|rest| rest.chars().next()) {
        if !is_js_whitespace(character) {
            break;
        }
        index += character.len_utf8();
    }
    index
}

fn consume_ascii_digits(value: &str, start: usize) -> usize {
    let bytes = value.as_bytes();
    let mut index = start;
    while bytes.get(index).is_some_and(|byte| byte.is_ascii_digit()) {
        index += 1;
    }
    index
}

struct PercentMatch<'a> {
    percent_digits: &'a str,
    tail: &'a str,
}

fn find_percent_match(line: &str) -> Option<PercentMatch<'_>> {
    let bytes = line.as_bytes();
    let mut search = 0_usize;
    loop {
        let colon = search + line.get(search..)?.find(':')?;
        let after_colon = colon + 1;
        let after_space = skip_js_whitespace(line, after_colon);
        if after_space > after_colon {
            let digits_end = consume_ascii_digits(line, after_space);
            if digits_end > after_space
                && bytes.get(digits_end) == Some(&b'%')
                && let Some(digits) = line.get(after_space..digits_end)
            {
                let after_percent = digits_end + 1;
                let after_space2 = skip_js_whitespace(line, after_percent);
                if after_space2 > after_percent && bytes.get(after_space2) == Some(&b'(') {
                    let first_end = consume_ascii_digits(line, after_space2 + 1);
                    if first_end > after_space2 + 1 && bytes.get(first_end) == Some(&b'/') {
                        let second_end = consume_ascii_digits(line, first_end + 1);
                        if second_end > first_end + 1 && bytes.get(second_end) == Some(&b')') {
                            let tail_start = second_end + 1;
                            if let Some(tail) = line.get(tail_start..) {
                                return Some(PercentMatch {
                                    percent_digits: digits,
                                    tail,
                                });
                            }
                        }
                    }
                }
            }
        }
        search = after_colon;
    }
}

fn parse_percent(digits: &str) -> Option<f64> {
    match digits.parse::<f64>() {
        Ok(value) if value.is_finite() => Some(value.clamp(0.0, 100.0)),
        _ => None,
    }
}

/// `parseGitCloneProgressLine`: each bare-CR progress redraw is expected as its own line.
pub fn parse_git_clone_progress_line(line: &str) -> Option<GitCloneProgressLine> {
    let trimmed = js_trim(line);
    let stage = STAGE_PREFIXES
        .iter()
        .find(|(prefix, _)| trimmed.starts_with(prefix))
        .map(|(_, stage)| (*stage).to_string())?;
    let Some(found) = find_percent_match(trimmed) else {
        return Some(GitCloneProgressLine {
            stage,
            percent: None,
            detail: None,
        });
    };
    let mut tail = js_trim_end(found.tail);
    if let Some(without_suffix) = tail.strip_suffix(DONE_SUFFIX) {
        tail = js_trim_end(without_suffix);
    }
    if !tail.is_empty() && !tail.starts_with(',') {
        return Some(GitCloneProgressLine {
            stage,
            percent: None,
            detail: None,
        });
    }
    let raw_detail = tail.get(1..).map(js_trim).unwrap_or("");
    let detail = if !raw_detail.is_empty() && raw_detail != "done." {
        Some(raw_detail.to_string())
    } else {
        None
    };
    Some(GitCloneProgressLine {
        stage,
        percent: parse_percent(found.percent_digits),
        detail,
    })
}

/// Git counts filtered files only as each one lands, so this prefix marks its Git LFS phase.
pub fn is_git_filter_progress_line(line: &str) -> bool {
    line.trim_start_matches(is_js_whitespace)
        .starts_with("Filtering content")
}

fn format_fixed(value: f64, digits: usize) -> String {
    match digits {
        2 => format!("{value:.2}"),
        1 => format!("{value:.1}"),
        _ => format!("{value}"),
    }
}

/// Git prints nothing while a Git LFS object downloads; this reports the bytes of the
/// unfinished ones.
pub fn git_lfs_download_progress_line(
    partial_bytes: f64,
    percent: Option<f64>,
) -> GitCloneProgressLine {
    let gib = 1024.0_f64.powi(3);
    let mib = 1024.0_f64.powi(2);
    let size = if partial_bytes >= gib {
        format!("{} GiB", format_fixed(partial_bytes / gib, 2))
    } else {
        format!("{} MiB", format_fixed(partial_bytes / mib, 1))
    };
    GitCloneProgressLine {
        stage: "checkout".to_string(),
        percent,
        detail: Some(format!("Downloading Git LFS objects: {size} in progress")),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn line(stage: &str, percent: Option<f64>, detail: Option<&str>) -> GitCloneProgressLine {
        GitCloneProgressLine {
            stage: stage.to_string(),
            percent,
            detail: detail.map(str::to_string),
        }
    }

    #[test]
    fn rejects_lines_without_a_stage_prefix() {
        assert_eq!(
            parse_git_clone_progress_line("Cloning into 'repo'..."),
            None
        );
        assert_eq!(parse_git_clone_progress_line(""), None);
    }

    #[test]
    fn maps_every_stage_prefix() {
        assert_eq!(STAGE_PREFIXES.len(), 8);
        for (prefix, stage) in STAGE_PREFIXES {
            assert_eq!(
                parse_git_clone_progress_line(&format!("  {prefix}: 10% (1/10), 1.0 KiB  ")),
                Some(line(stage, Some(10.0), Some("1.0 KiB")))
            );
        }
    }

    #[test]
    fn returns_a_stage_without_percent_when_no_counter_is_present() {
        assert_eq!(
            parse_git_clone_progress_line("Receiving objects: 42% (10/20)"),
            Some(line("receiving", Some(42.0), None))
        );
        assert_eq!(
            parse_git_clone_progress_line("Resolving deltas: 3"),
            Some(line("resolving", None, None))
        );
    }

    #[test]
    fn parses_detail_and_done_suffix() {
        assert_eq!(
            parse_git_clone_progress_line("Receiving objects:  42% (10/20), 1.2 MiB | 3 MiB/s"),
            Some(line("receiving", Some(42.0), Some("1.2 MiB | 3 MiB/s")))
        );
        assert_eq!(
            parse_git_clone_progress_line("remote: Counting objects: 100% (20/20), done."),
            Some(line("counting", Some(100.0), None))
        );
        assert_eq!(
            parse_git_clone_progress_line("remote: Compressing objects: 100% (20/20), done. \r"),
            Some(line("counting", Some(100.0), None))
        );
        assert_eq!(
            parse_git_clone_progress_line("Receiving objects:  10% (1/10), done.extra"),
            Some(line("receiving", Some(10.0), Some("done.extra")))
        );
        assert_eq!(
            parse_git_clone_progress_line("Updating files:  50% (5/10),  .  "),
            Some(line("checkout", Some(50.0), Some(".")))
        );
    }

    #[test]
    fn rejects_non_comma_tails_and_clamps_or_drops_percent() {
        assert_eq!(
            parse_git_clone_progress_line("Receiving objects: 50% (5/10) garbage"),
            Some(line("receiving", None, None))
        );
        assert_eq!(
            parse_git_clone_progress_line("Receiving objects: 250% (5/10), speed"),
            Some(line("receiving", Some(100.0), Some("speed")))
        );
        let huge = "9".repeat(400);
        assert_eq!(
            parse_git_clone_progress_line(&format!("Receiving objects: {huge}% (5/10), speed")),
            Some(line("receiving", None, Some("speed")))
        );
        assert_eq!(
            parse_git_clone_progress_line("Receiving objects: 0% (0/10), done."),
            Some(line("receiving", Some(0.0), None))
        );
    }

    #[test]
    fn detects_git_filter_progress_with_leading_whitespace() {
        assert!(is_git_filter_progress_line(
            "Filtering content:  10% (1/10)"
        ));
        assert!(is_git_filter_progress_line(" \tFiltering content: done."));
        assert!(!is_git_filter_progress_line("Receiving objects: 10%"));
        assert!(!is_git_filter_progress_line("filtering content"));
    }

    #[test]
    fn formats_git_lfs_download_progress() {
        assert_eq!(
            git_lfs_download_progress_line(0.0, None),
            line(
                "checkout",
                None,
                Some("Downloading Git LFS objects: 0.0 MiB in progress")
            )
        );
        assert_eq!(
            git_lfs_download_progress_line(1024.0 * 1024.0, Some(25.0)),
            line(
                "checkout",
                Some(25.0),
                Some("Downloading Git LFS objects: 1.0 MiB in progress")
            )
        );
        assert_eq!(
            git_lfs_download_progress_line(1024.0_f64.powi(3), Some(50.0)),
            line(
                "checkout",
                Some(50.0),
                Some("Downloading Git LFS objects: 1.00 GiB in progress")
            )
        );
        assert_eq!(
            git_lfs_download_progress_line(1536.0 * 1024.0 * 1024.0, None),
            line(
                "checkout",
                None,
                Some("Downloading Git LFS objects: 1.50 GiB in progress")
            )
        );
    }
}
