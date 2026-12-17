use serde_json::{Map, Value};

pub const CLAUDE_RESUME_COMPACTION_NEVER_ANSWER: &str = "Don't ask again";
pub const CLAUDE_RESUME_COMPACTION_COMPACT_ANSWER: &str = "Compact and continue";
pub const COMPACTION_SUGGESTION_MIN_TOKENS: u64 = 200_000;

pub fn format_claude_resume_compaction_question(age_minutes: u64, estimated_tokens: u64) -> String {
    let age_label = if age_minutes >= 60 {
        format!("{}h {}m", age_minutes / 60, age_minutes % 60)
    } else {
        format!("{age_minutes}m")
    };
    let tokens = crate::js_text::en_us_integer(estimated_tokens);
    format!(
        "This session is {age_label} old and uses {tokens} tokens. Compact it before continuing?"
    )
}

fn parse_age_label(s: &str) -> Option<(&str, usize)> {
    // Try <digits>h <digits>m or <digits>m, return (age_label, consumed_len) where consumed_len is length of age label substring
    // First try h m
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i] as char).is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        return None;
    }
    if i < bytes.len() && bytes[i] == b'h' {
        i += 1;
        if i >= bytes.len() || bytes[i] != b' ' {
            return None;
        }
        i += 1;
        let start_m = i;
        while i < bytes.len() && (bytes[i] as char).is_ascii_digit() {
            i += 1;
        }
        if start_m == i {
            return None;
        }
        if i < bytes.len() && bytes[i] == b'm' {
            i += 1;
            Some((&s[..i], i))
        } else {
            None
        }
    } else if s.as_bytes().get(i).copied() == Some(b'm') {
        i += 1;
        Some((&s[..i], i))
    } else {
        None
    }
}

fn parse_tokens(s: &str) -> Option<usize> {
    // 1 to 3 digits followed by any number of ,<3 digits> groups
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut count = 0;
    while i < bytes.len() && (bytes[i] as char).is_ascii_digit() && count < 3 {
        i += 1;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    // Then groups ,<3 digits>
    while i + 1 < bytes.len() && bytes[i] == b',' {
        let mut c = 0;
        let mut j = i + 1;
        while j < bytes.len() && (bytes[j] as char).is_ascii_digit() && c < 3 {
            j += 1;
            c += 1;
        }
        if c == 0 || c > 3 {
            return None;
        }
        // Need to ensure we had 3 digits? Actually spec says 1 to 3 digits groups, but for validity we need exactly 3? The issue says 1 to 3 digits followed by any number of ,<3 digits> groups. For groups, should be exactly 3? In examples, 1,234,567 has groups 234 and 567 both 3. But spec says <3 digits for groups? Actually it says 1 to 3 digits followed by any number of ,<3 digits> groups. So first part 1-3, then groups each , plus 3? Or , plus 1-3? The issue says 12,34 is invalid (group 2 digits should be invalid), so groups must be exactly 3? Let's check: "12,34" would be first 2 digits "12" then group ",34" with 2 digits. If groups must be exactly 3, then 12,34 invalid. If groups 1-3, then 12,34 would be valid (2 digits). Since it's invalid per test false case, groups must be exactly 3? Wait test says " … 5m old and uses 12,34 tokens. …" false. So 12,34 invalid, implying groups must be exactly 3.
        // So first part 1-3, then groups , + exactly 3 digits.
        if c != 3 {
            return None;
        }
        i = j;
    }
    Some(i)
}

pub fn is_claude_resume_compaction_question(question: &str) -> bool {
    // Whole string match
    let prefix = "This session is ";
    if !question.starts_with(prefix) {
        return false;
    }
    let after_prefix = &question[prefix.len()..];
    let (age_label, consumed) = match parse_age_label(after_prefix) {
        Some(v) => v,
        None => return false,
    };
    let after_age = &after_prefix[consumed..];
    if !after_age.starts_with(" old and uses ") {
        return false;
    }
    let tokens_part = &after_age[" old and uses ".len()..];
    let tokens_len = match parse_tokens(tokens_part) {
        Some(l) => l,
        None => return false,
    };
    let after_tokens = &tokens_part[tokens_len..];
    if after_tokens != " tokens. Compact it before continuing?" {
        return false;
    }
    let _ = age_label;
    true
}

fn extract_age_label(question: &str) -> Option<String> {
    let prefix = "This session is ";
    if !question.starts_with(prefix) {
        return None;
    }
    let after_prefix = &question[prefix.len()..];
    let (age_label, consumed) = parse_age_label(after_prefix)?;
    let after_age = &after_prefix[consumed..];
    if !after_age.starts_with(" old and uses ") {
        return None;
    }
    let tokens_part = &after_age[" old and uses ".len()..];
    let tokens_len = parse_tokens(tokens_part)?;
    let after_tokens = &tokens_part[tokens_len..];
    if after_tokens != " tokens. Compact it before continuing?" {
        return None;
    }
    Some(age_label.to_owned())
}

pub fn claude_resume_compaction_age(
    question_text_by_id: Option<&Map<String, Value>>,
    answers: &Map<String, Value>,
) -> Option<String> {
    for (id, answer_val) in answers {
        let text = if let Some(map) = question_text_by_id {
            if let Some(Value::String(s)) = map.get(id) {
                s.as_str()
            } else {
                id.as_str()
            }
        } else {
            id.as_str()
        };
        if !is_claude_resume_compaction_question(text) {
            continue;
        }
        let age_label = extract_age_label(text)?;
        // answer is array or single value treated as one-item array, contains string "Compact and continue"
        let answer_array: Vec<&Value> = if let Some(arr) = answer_val.as_array() {
            arr.iter().collect()
        } else {
            vec![answer_val]
        };
        for ans in answer_array {
            if let Value::String(s) = ans
                && s == CLAUDE_RESUME_COMPACTION_COMPACT_ANSWER
            {
                return Some(age_label);
            }
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn format_cases() {
        assert_eq!(
            format_claude_resume_compaction_question(0, 0),
            "This session is 0m old and uses 0 tokens. Compact it before continuing?"
        );
        assert_eq!(
            format_claude_resume_compaction_question(5, 1234),
            "This session is 5m old and uses 1,234 tokens. Compact it before continuing?"
        );
        assert_eq!(
            format_claude_resume_compaction_question(59, 999),
            "This session is 59m old and uses 999 tokens. Compact it before continuing?"
        );
        assert_eq!(
            format_claude_resume_compaction_question(60, 1000),
            "This session is 1h 0m old and uses 1,000 tokens. Compact it before continuing?"
        );
        assert_eq!(
            format_claude_resume_compaction_question(61, 200000),
            "This session is 1h 1m old and uses 200,000 tokens. Compact it before continuing?"
        );
        assert_eq!(
            format_claude_resume_compaction_question(125, 1234567),
            "This session is 2h 5m old and uses 1,234,567 tokens. Compact it before continuing?"
        );
        assert_eq!(
            format_claude_resume_compaction_question(1440, 12),
            "This session is 24h 0m old and uses 12 tokens. Compact it before continuing?"
        );
    }

    #[test]
    fn is_question() {
        assert!(is_claude_resume_compaction_question(
            "This session is 1h 1m old and uses 200,000 tokens. Compact it before continuing?"
        ));
        assert!(is_claude_resume_compaction_question(
            "This session is 5m old and uses 0 tokens. Compact it before continuing?"
        ));
        assert!(is_claude_resume_compaction_question(
            "This session is 5m old and uses 1,234,567 tokens. Compact it before continuing?"
        ));
        assert!(!is_claude_resume_compaction_question(
            "This session is 5m old and uses 1234 tokens. Compact it before continuing?"
        ));
        assert!(!is_claude_resume_compaction_question(
            "This session is 5m old and uses 12,34 tokens. Compact it before continuing?"
        ));
        assert!(!is_claude_resume_compaction_question(
            "This session is 1h old and uses 1 tokens. Compact it before continuing?"
        ));
        assert!(!is_claude_resume_compaction_question(
            "This session is 5m old and uses 1,234 tokens. Compact it before continuing? "
        ));
    }

    #[test]
    fn age() {
        let q = "This session is 2h 5m old and uses 300,000 tokens. Compact it before continuing?";
        let q7 = "This session is 7m old and uses 300,000 tokens. Compact it before continuing?";

        let answers1 = {
            let mut m = Map::new();
            m.insert(
                q.to_owned(),
                Value::String("Compact and continue".to_owned()),
            );
            m
        };
        assert_eq!(
            claude_resume_compaction_age(None, &answers1),
            Some("2h 5m".to_owned())
        );

        let map = {
            let mut m = Map::new();
            m.insert("q1".to_owned(), Value::String(q.to_owned()));
            m
        };
        let answers2 = {
            let mut m = Map::new();
            m.insert(
                "q1".to_owned(),
                json!(["Don't ask again", "Compact and continue"]),
            );
            m
        };
        assert_eq!(
            claude_resume_compaction_age(Some(&map), &answers2),
            Some("2h 5m".to_owned())
        );

        let answers3 = {
            let mut m = Map::new();
            m.insert("q1".to_owned(), Value::String("Don't ask again".to_owned()));
            m
        };
        assert_eq!(claude_resume_compaction_age(Some(&map), &answers3), None);

        let answers4 = {
            let mut m = Map::new();
            m.insert(
                "other".to_owned(),
                Value::String("Compact and continue".to_owned()),
            );
            m
        };
        assert_eq!(claude_resume_compaction_age(None, &answers4), None);

        let map5 = {
            let mut m = Map::new();
            m.insert("q1".to_owned(), Value::String("nope".to_owned()));
            m
        };
        let answers5 = {
            let mut m = Map::new();
            m.insert(
                "q1".to_owned(),
                Value::String("Compact and continue".to_owned()),
            );
            m.insert(q7.to_owned(), json!(["Compact and continue"]));
            m
        };
        assert_eq!(
            claude_resume_compaction_age(Some(&map5), &answers5),
            Some("7m".to_owned())
        );
    }
}
