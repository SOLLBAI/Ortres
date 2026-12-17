//! Available-memory parsers ported from `packages/shared/src/availableMemory.ts`.

/// JavaScript's `\s`: the set `crate::js_text::is_js_space` uses once that module is on main.
fn is_js_space(character: char) -> bool {
    matches!(
        character,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (index, character) in text.char_indices() {
        if is_line_terminator(character) {
            let next = index + character.len_utf8();
            if next <= text.len() {
                starts.push(next);
            }
        }
    }
    starts
}

fn consume_js_spaces(text: &str) -> (usize, bool) {
    let mut length = 0;
    let mut any = false;
    for character in text.chars() {
        if !is_js_space(character) {
            break;
        }
        length += character.len_utf8();
        any = true;
    }
    (length, any)
}

fn ascii_digit_count(text: &str) -> usize {
    text.bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count()
}

fn find_page_size(output: &str) -> Option<u64> {
    let needle = "page size of ";
    let mut search_from = 0;
    while let Some(relative) = output.get(search_from..).and_then(|rest| rest.find(needle)) {
        let needle_start = search_from.saturating_add(relative);
        let after_start = needle_start.saturating_add(needle.len());
        if let Some(after) = output.get(after_start..) {
            let digit_count = ascii_digit_count(after);
            if digit_count > 0
                && let Some(digits) = after.get(..digit_count)
                && after
                    .get(digit_count..)
                    .is_some_and(|rest| rest.starts_with(" bytes"))
            {
                return digits.parse::<u64>().ok();
            }
        }
        search_from = needle_start.saturating_add(1);
    }
    None
}

fn find_vm_stat_pages(output: &str, label: &str) -> Option<u64> {
    for start in line_starts(output) {
        let Some(rest) = output.get(start..) else {
            continue;
        };
        let Some(after_label) = rest.strip_prefix(label) else {
            continue;
        };
        let (space_count, has_space) = consume_js_spaces(after_label);
        if !has_space {
            continue;
        }
        let Some(after_space) = after_label.get(space_count..) else {
            continue;
        };
        let digit_count = ascii_digit_count(after_space);
        if digit_count == 0 {
            continue;
        }
        let Some(digits) = after_space.get(..digit_count) else {
            continue;
        };
        let Some(after_digits) = after_space.get(digit_count..) else {
            continue;
        };
        if !after_digits.starts_with('.') {
            continue;
        }
        return digits.parse::<u64>().ok();
    }
    None
}

/// Free + inactive + speculative pages, in bytes, from `vm_stat` output.
pub fn darwin_available_memory(output: &str) -> Option<u64> {
    let page_size = find_page_size(output)?;
    let free = find_vm_stat_pages(output, "Pages free:")?;
    let inactive = find_vm_stat_pages(output, "Pages inactive:")?;
    let speculative = find_vm_stat_pages(output, "Pages speculative:")?;
    if page_size == 0 {
        return None;
    }
    let pages = free.checked_add(inactive)?.checked_add(speculative)?;
    let available = pages.checked_mul(page_size)?;
    if available > 9_007_199_254_740_991 {
        return None;
    }
    Some(available)
}

/// `MemAvailable` in bytes from `/proc/meminfo`.
pub fn linux_mem_available_bytes(meminfo: &str) -> Option<u64> {
    for start in line_starts(meminfo) {
        let Some(rest) = meminfo.get(start..) else {
            continue;
        };
        let Some(after_label) = rest.strip_prefix("MemAvailable:") else {
            continue;
        };
        let (space_count, has_space) = consume_js_spaces(after_label);
        if !has_space {
            continue;
        }
        let Some(after_space) = after_label.get(space_count..) else {
            continue;
        };
        let digit_count = ascii_digit_count(after_space);
        if digit_count == 0 {
            continue;
        }
        let Some(digits) = after_space.get(..digit_count) else {
            continue;
        };
        let Some(after_digits) = after_space.get(digit_count..) else {
            continue;
        };
        let (space_count, has_space) = consume_js_spaces(after_digits);
        if !has_space {
            continue;
        }
        let Some(after_space) = after_digits.get(space_count..) else {
            continue;
        };
        let Some(after_kb) = after_space.strip_prefix("kB") else {
            continue;
        };
        let at_line_end = match after_kb.chars().next() {
            None => true,
            Some(character) => is_line_terminator(character),
        };
        if !at_line_end {
            continue;
        }
        return digits
            .parse::<u64>()
            .ok()
            .and_then(|value| value.checked_mul(1024));
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const VM: &str = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free:                               12345.\nPages active:                            99999.\nPages inactive:                          2000.\nPages speculative:                        300.\n";

    #[test]
    fn parses_darwin_available_memory() {
        assert_eq!(darwin_available_memory(VM), Some(239_943_680));

        let without_speculative =
            VM.replace("Pages speculative:                        300.\n", "");
        assert_eq!(darwin_available_memory(&without_speculative), None);

        let zero_page = VM.replace("16384", "0");
        assert_eq!(darwin_available_memory(&zero_page), None);

        let leading_space = VM.replace("Pages free", " Pages free");
        assert_eq!(darwin_available_memory(&leading_space), None);
    }

    #[test]
    fn parses_linux_mem_available() {
        assert_eq!(
            linux_mem_available_bytes(
                "MemTotal:       16314424 kB\nMemFree:         1234567 kB\nMemAvailable:    8000000 kB\n"
            ),
            Some(8_192_000_000)
        );
        assert_eq!(linux_mem_available_bytes("MemTotal: 1 kB\n"), None);
        assert_eq!(linux_mem_available_bytes("MemAvailable: 5 kB \n"), None);
    }
}
