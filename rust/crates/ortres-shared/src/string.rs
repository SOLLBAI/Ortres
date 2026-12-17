use crate::js_text::js_trim;

/// `truncate(text, maxLength)`. TypeScript's default `maxLength` is 50; callers pass it.
pub fn truncate(text: &str, max_length: usize) -> String {
    let trimmed = js_trim(text);
    let characters: Vec<char> = trimmed.chars().collect();
    if characters.len() <= max_length {
        return trimmed.to_owned();
    }
    let mut out: String = characters.into_iter().take(max_length).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn trims_and_truncates_by_characters() {
        assert_eq!(truncate("  hello world  ", 50), "hello world");
        assert_eq!(truncate("abcdef", 3), "abc...");
        assert_eq!(truncate("abc", 3), "abc");
        assert_eq!(truncate("", 3), "");
        assert_eq!(truncate("héllo wörld", 5), "héllo...");
        assert_eq!(truncate("👍👍👍👍", 2), "👍👍...");
        let long = "a".repeat(51);
        assert_eq!(truncate(&long, 50), format!("{}...", "a".repeat(50)));
    }
}
