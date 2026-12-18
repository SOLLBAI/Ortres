//! Port of `apps/server/src/orchestration-v2/placeholderThreadTitle.ts`.

// An agent may create a thread with neither a title nor a prompt; its name is then a placeholder
// that the first message should replace, unlike a title the caller chose.
/// `placeholderThreadTitle`.
pub fn placeholder_thread_title(parent_title: &str, index: i64) -> String {
    format!("{parent_title} thread {}", index + 1)
}

/// `isPlaceholderThreadTitle`: `/ thread \d+$/u.test(title)`.
pub fn is_placeholder_thread_title(title: &str) -> bool {
    let bytes = title.as_bytes();
    let digits_start = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_digit())
        .map_or(0, |position| position + 1);
    digits_start < bytes.len() && bytes[..digits_start].ends_with(b" thread ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_thread_title_appends_one_based_index() {
        assert_eq!(placeholder_thread_title("Parent", 0), "Parent thread 1");
        assert_eq!(placeholder_thread_title("Parent", 2), "Parent thread 3");
        assert_eq!(placeholder_thread_title("", 9), " thread 10");
    }

    #[test]
    fn placeholder_thread_title_recognizes_generated_and_trailing_number_titles() {
        assert!(is_placeholder_thread_title("Parent thread 1"));
        assert!(is_placeholder_thread_title("Parent thread 12"));
        assert!(is_placeholder_thread_title("Parent thread 0"));
    }

    #[test]
    fn placeholder_thread_title_rejects_other_titles() {
        assert!(!is_placeholder_thread_title("Parent thread "));
        assert!(!is_placeholder_thread_title("Parent thread 1x"));
        assert!(!is_placeholder_thread_title("Parent thread x"));
        assert!(!is_placeholder_thread_title("Parent thread1"));
        assert!(!is_placeholder_thread_title("Custom title"));
        assert!(!is_placeholder_thread_title("Parent thread 1\n"));
    }
}
