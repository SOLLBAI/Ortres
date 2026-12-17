fn fold_characters(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{03C2}' => '\u{03C3}',
            '\u{2018}' | '\u{2019}' => '\'',
            _ => c,
        })
        .collect()
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn fold_thread_search_case(text: &str) -> String {
    let lowered = fold_characters(&text.to_lowercase());
    if utf16_len(&lowered) == utf16_len(text) {
        return lowered;
    }
    let mut out = String::new();
    for ch in text.chars() {
        let lower_str = ch.to_lowercase().to_string();
        let mut l = fold_characters(&lower_str);
        if let Some(idx) = l.find("i\u{0307}") {
            l = l.replacen("i\u{0307}", "i", 1);
            let _ = idx;
        }
        let orig_units = ch.to_string().encode_utf16().count();
        if l.encode_utf16().count() == orig_units {
            out.push_str(&l);
        } else {
            out.push(ch);
        }
    }
    out
}

fn scan(text: &str, query: &str) -> Vec<usize> {
    if text.is_empty() || query.is_empty() {
        return vec![];
    }
    let folded_text = fold_thread_search_case(text);
    let folded_query = fold_thread_search_case(query);
    if folded_text.is_empty() || folded_query.is_empty() {
        return vec![];
    }
    let text_units: Vec<u16> = folded_text.encode_utf16().collect();
    let query_units: Vec<u16> = folded_query.encode_utf16().collect();
    if query_units.is_empty() {
        return vec![];
    }
    let mut offsets = Vec::new();
    let mut start = 0usize;
    while start + query_units.len() <= text_units.len() {
        let mut found = None;
        for i in start..=text_units.len() - query_units.len() {
            if text_units[i..i + query_units.len()] == query_units[..] {
                found = Some(i);
                break;
            }
        }
        if let Some(pos) = found {
            offsets.push(pos);
            start = pos + query_units.len();
        } else {
            break;
        }
    }
    offsets
}

pub fn count_thread_search_occurrences(text: &str, query: &str) -> usize {
    scan(text, query).len()
}

pub fn find_thread_search_occurrences(text: &str, query: &str) -> Vec<usize> {
    scan(text, query)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn cases() {
        let cases = vec![
            ("Hello hello HELLO", "hello", vec![0, 6, 12], 3),
            ("aaaa", "aa", vec![0, 2], 2),
            ("", "a", vec![], 0),
            ("abc", "", vec![], 0),
            ("ΣΊΣΥΦΟΣ", "σ", vec![0, 2, 6], 3),
            ("it’s here, it's there", "it's", vec![0, 11], 2),
            ("İstanbul istanbul", "i", vec![0, 9], 2),
            ("İstanbul", "istanbul", vec![0], 1),
            ("Straße STRASSE", "strasse", vec![7], 1),
            ("Kelvin \u{212A} k", "k", vec![0, 7, 9], 3),
            ("😀a😀a", "a", vec![2, 5], 2),
            ("ﬁle file", "file", vec![4], 1),
        ];
        for (text, query, expected_offsets, expected_count) in cases {
            assert_eq!(
                find_thread_search_occurrences(text, query),
                expected_offsets,
                "text {:?} query {:?}",
                text,
                query
            );
            assert_eq!(
                count_thread_search_occurrences(text, query),
                expected_count,
                "text {:?} query {:?}",
                text,
                query
            );
        }
    }
}
