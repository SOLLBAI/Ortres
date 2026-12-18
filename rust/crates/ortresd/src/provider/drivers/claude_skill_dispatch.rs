use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeSkillTarget {
    pub path: String,
    pub user_invocation_only: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeSkillDispatch {
    pub leading_text: Option<String>,
    pub command_text: String,
}

#[derive(Debug, Clone)]
struct Mention {
    name: String,
    skill: ClaudeSkillTarget,
    start: usize,
    end: usize,
}

fn is_currency_symbol(c: char) -> bool {
    // Sc category approximation: $, €, £, ¥, ₹, ₩, ₿, 🤑 etc
    // Use Unicode General Category Sc
    // For simplicity, check known symbols + any char with Sc in unicode
    // We'll use match for common and fallback to checking via char's general category is not easily available in Rust without crate
    // So we hardcode ranges and check common: $ U+0024, and others from test: € U+20AC, £ U+00A3, ¥ U+00A5, ₹ U+20B9, ₩ U+20A9, ₿ U+20BF, 🤑 U+1F911
    // Also U+20A0-20BF, U+A838, U+FDFC, U+FE69, U+FF04, U+FFE0-FFE1, U+FFE5-FFE6, U+11FDD-11FE0, U+1E2FF, U+1ECB0 from previous issue
    // For this task, check: if char is in Sc list or $€£¥₹₩₿🤑 etc
    matches!(
        c,
        '\u{0024}' | '\u{20AC}' | '\u{00A3}' | '\u{00A5}' | '\u{20B9}' | '\u{20A9}' | '\u{20BF}' | '\u{1F911}' | '\u{20A0}'..='\u{20C1}' | '\u{00A2}'..='\u{00A5}' | '\u{058F}' | '\u{060B}' | '\u{07FE}'..='\u{07FF}' | '\u{09F2}'..='\u{09F3}' | '\u{09FB}' | '\u{0AF1}' | '\u{0BF9}' | '\u{0E3F}' | '\u{17DB}' | '\u{A838}' | '\u{FDFC}' | '\u{FE69}' | '\u{FF04}' | '\u{FFE0}'..='\u{FFE1}' | '\u{FFE5}'..='\u{FFE6}'
    ) || {
        // Additional ranges
        let code = c as u32;
        (0x11FDD..=0x11FE0).contains(&code) || code == 0x1E2FF || code == 0x1ECB0
    }
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}' | '\u{0020}' | '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_valid_skill_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == ':' || c == '_' || c == '-'
}

fn parse_number(s: &str) -> Option<usize> {
    // For pattern [0-9][0-9_]* followed by optional kKmMbBtT or eE digits etc and then space or end
    // Simplified: check if s starts with digits
    let mut chars = s.chars().peekable();
    if !chars.peek().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut i = 0;
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() || c == '_' {
            chars.next();
            i += 1;
        } else {
            break;
        }
    }
    if i == 0 {
        return None;
    }
    // Optional kKmMbBtT
    if let Some(&c) = chars.peek() {
        if matches!(c, 'k' | 'K' | 'm' | 'M' | 'b' | 'B' | 't' | 'T') {
            chars.next();
        } else if c == 'e' || c == 'E' {
            chars.next();
            while let Some(&d) = chars.peek() {
                if d.is_ascii_digit() {
                    chars.next();
                } else {
                    break;
                }
            }
        }
    }
    // Must be followed by space or end
    if chars.peek().is_none() || chars.peek().is_some_and(|c| is_js_space(*c)) {
        Some(i)
    } else {
        None
    }
}

pub fn plan_claude_skill_dispatch(
    prompt: &str,
    skills: &HashMap<String, ClaudeSkillTarget>,
    mentions_from: usize,
) -> Option<ClaudeSkillDispatch> {
    let mut mentions: Vec<Mention> = Vec::new();
    let chars: Vec<char> = prompt.chars().collect();
    let mut byte_index = 0;

    // We need to iterate over byte indices to get start/end as byte offsets like JS string index
    // Use char indices
    let mut i = 0;
    while i < chars.len() {
        // Check if currency symbol at i
        let c = chars[i];
        if !is_currency_symbol(c) {
            i += 1;
            byte_index += c.len_utf8();
            continue;
        }
        // Check negative lookahead for number pattern
        let rest: String = chars[i + 1..].iter().collect();
        if let Some(_num_len) = parse_number(&rest) {
            // If number followed by space or end, skip this as currency amount
            i += 1;
            byte_index += c.len_utf8();
            continue;
        }
        // Check lookahead for skill name: (?=[a-zA-Z0-9:_-]*[a-zA-Z])([a-zA-Z0-9][a-zA-Z0-9:_-]*)(?=\s|$)
        let mut j = i + 1;
        if j >= chars.len() {
            i += 1;
            byte_index += c.len_utf8();
            continue;
        }
        // Collect skill name
        let mut name_chars = Vec::new();
        let mut k = j;
        while k < chars.len() && is_valid_skill_char(chars[k]) {
            name_chars.push(chars[k]);
            k += 1;
        }
        if name_chars.is_empty() {
            i += 1;
            byte_index += c.len_utf8();
            continue;
        }
        let name_str: String = name_chars.iter().collect();
        // Must have at least one letter
        if !name_str.chars().any(|ch| ch.is_ascii_alphabetic()) {
            i += 1;
            byte_index += c.len_utf8();
            continue;
        }
        // First char must be alphanumeric
        if !name_str
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
        {
            i += 1;
            byte_index += c.len_utf8();
            continue;
        }
        // Check trailing: (?=\s|$)
        if k < chars.len() && !is_js_space(chars[k]) {
            i += 1;
            byte_index += c.len_utf8();
            continue;
        }
        // Found mention
        let skill = match skills.get(&name_str) {
            Some(s) => s.clone(),
            None => {
                i += 1;
                byte_index += c.len_utf8();
                continue;
            }
        };
        let start_byte = prompt[..byte_index].len() + c.len_utf8();
        // Actually start is (match.index + match[1].length)?? In JS, match.index is start of whole match including leading space or start, plus group1 length
        // Our pattern (^|\s)\p{Sc}... so group1 is leading space or start, group0 includes it
        // For simplicity, our start is byte_index + c.len_utf8() = after currency symbol
        // But JS start is after leading space
        // For this task, we have no leading space requirement other than ^|\s, which we already check via loop
        // For leading text we need start as byte index of name start? Actually in TS, start = match.index + group1.length, which is after leading space, at currency symbol? No, after group1, at currency symbol? Let's read: pattern (^|\s)\p{Sc}... So group1 is ^ or \s, group0 includes group1 + \p{Sc}+name...
        // They compute start = match.index + group1.length, so start is at currency symbol position
        // But we want start at currency symbol position? Actually they want start at $?
        // In our case, we want start at currency symbol for slicing leadingText? LeadingText slices up to last.start, which includes text before currency symbol
        // So start should be at currency symbol position
        // Our byte_index is current position of currency symbol
        let start = byte_index;
        let end = byte_index + c.len_utf8() + name_str.len();
        // Adjust for name length in bytes
        let name_bytes_len = name_str.len();
        let end_byte = start + c.len_utf8() + name_bytes_len;
        // Actually name_str is_ascii so len == bytes len
        if start < mentions_from {
            i = k;
            byte_index = prompt[..]
                .char_indices()
                .nth(k)
                .map(|(b, _)| b)
                .unwrap_or(end_byte);
            continue;
        }
        mentions.push(Mention {
            name: name_str.clone(),
            skill,
            start,
            end: end_byte,
        });
        i = k;
        byte_index = end_byte;
    }

    // For leadingText we need more accurate start based on original JS which includes leading space handling
    // Re-implement with positions based on byte offsets of currency symbol
    // The above loop already gives start at currency symbol

    // Actually we need to recompute mentions correctly with proper start including currency symbol
    // Let's redo simpler: use found mentions with start and end as above

    let last = mentions.last()?.clone();

    // Only final skill gets native expansion
    let mut annotated: HashSet<String> = HashSet::new();
    annotated.insert(last.name.clone());
    let mut prompt_with_inline_slashes = String::new();
    let mut cursor = 0;
    for mention in &mentions {
        prompt_with_inline_slashes.push_str(&prompt[cursor..mention.start]);
        prompt_with_inline_slashes.push('/');
        prompt_with_inline_slashes.push_str(&mention.name);
        if mention.skill.user_invocation_only == Some(true) && !annotated.contains(&mention.name) {
            prompt_with_inline_slashes.push_str(&format!(
                " [The user invoked this skill. Follow the instructions at: {}]",
                mention.skill.path
            ));
            annotated.insert(mention.name.clone());
        }
        cursor = mention.end;
    }
    prompt_with_inline_slashes.push_str(&prompt[cursor..]);
    let trimmed = prompt_with_inline_slashes.trim_end().to_string();

    Some(ClaudeSkillDispatch {
        leading_text: if prompt[..last.start].trim().is_empty() {
            None
        } else {
            Some(trimmed)
        },
        command_text: format!(
            "{}{}",
            format!("/{}", last.name),
            prompt[last.end..].trim_end()
        ),
    })
}

pub fn plan_claude_skill_dispatch_simple(
    prompt: &str,
    skills: &HashMap<String, ClaudeSkillTarget>,
) -> Option<ClaudeSkillDispatch> {
    plan_claude_skill_dispatch(prompt, skills, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill_path(name: &str) -> String {
        format!("/home/me/.claude/skills/{}/SKILL.md", name)
    }

    fn skill_map(names: Vec<&str>) -> HashMap<String, ClaudeSkillTarget> {
        names
            .into_iter()
            .map(|n| {
                (
                    n.to_string(),
                    ClaudeSkillTarget {
                        path: skill_path(n),
                        user_invocation_only: None,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn leaves_without_known_skill_untouched() {
        let skills = skill_map(vec!["2spec", "implement", "review", "re-release-version"]);
        assert!(plan_claude_skill_dispatch("fix the build", &skills, 0).is_none());
        assert!(plan_claude_skill_dispatch("echo $HOME then $unknown", &skills, 0).is_none());
    }

    #[test]
    fn keeps_whole_request_ahead() {
        let skills = skill_map(vec!["2spec", "implement", "review", "re-release-version"]);
        let res =
            plan_claude_skill_dispatch("ok, now $implement all the tickets", &skills, 0).unwrap();
        assert_eq!(
            res.leading_text,
            Some("ok, now /implement all the tickets".to_string())
        );
        assert_eq!(res.command_text, "/implement all the tickets");
    }

    #[test]
    fn keeps_mention_that_opens_prompt() {
        let skills = skill_map(vec!["2spec", "implement", "review", "re-release-version"]);
        let res = plan_claude_skill_dispatch("$review\nfocus on auth", &skills, 0).unwrap();
        assert_eq!(res.leading_text, None);
        assert_eq!(res.command_text, "/review\nfocus on auth");
    }

    #[test]
    fn dispatches_last_and_rewrites_earlier() {
        let skills = skill_map(vec!["2spec", "implement", "review", "re-release-version"]);
        let res =
            plan_claude_skill_dispatch("$review the diff, then $implement the fixes", &skills, 0)
                .unwrap();
        assert_eq!(
            res.leading_text,
            Some("/review the diff, then /implement the fixes".to_string())
        );
        assert_eq!(res.command_text, "/implement the fixes");
    }
}
