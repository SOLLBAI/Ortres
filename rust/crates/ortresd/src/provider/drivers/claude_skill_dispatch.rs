#![allow(dead_code)]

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
    matches!(
        c,
        '\u{0024}'
            | '\u{20AC}'
            | '\u{00A3}'
            | '\u{00A5}'
            | '\u{20B9}'
            | '\u{20A9}'
            | '\u{20BF}'
            | '\u{1F911}'
    ) || (0x20A0..=0x20CF).contains(&(c as u32))
        || (0x11FDD..=0x11FE0).contains(&(c as u32))
        || matches!(c as u32, 0x1E2FF | 0x1ECB0 | 0x00A2..=0x00A5 | 0x058F | 0x060B | 0x07FE..=0x07FF | 0x09F2..=0x09F3 | 0x09FB | 0x0AF1 | 0x0BF9 | 0x0E3F | 0x17DB | 0xA838 | 0xFDFC | 0xFE69 | 0xFF04 | 0xFFE0..=0xFFE1 | 0xFFE5..=0xFFE6)
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}' | '\u{0020}' | '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

pub fn plan_claude_skill_dispatch(
    prompt: &str,
    skills: &HashMap<String, ClaudeSkillTarget>,
    mentions_from: usize,
) -> Option<ClaudeSkillDispatch> {
    let mut mentions: Vec<Mention> = Vec::new();
    let chars: Vec<char> = prompt.chars().collect();
    let mut byte_pos = 0;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if !is_currency_symbol(c) {
            i += 1;
            byte_pos += c.len_utf8();
            continue;
        }
        if i > 0 && (chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_') {
            i += 1;
            byte_pos += c.len_utf8();
            continue;
        }
        let rest: String = chars[i + 1..].iter().collect();
        let mut digit_count = 0;
        let mut idx = 0;
        for ch in rest.chars() {
            if ch.is_ascii_digit() || ch == '_' {
                digit_count += 1;
                idx += ch.len_utf8();
            } else {
                break;
            }
        }
        if digit_count > 0 {
            let after_digits = &rest[idx..];
            let mut after = after_digits.chars().peekable();
            if let Some(&k) = after.peek() {
                if matches!(k, 'k' | 'K' | 'm' | 'M' | 'b' | 'B' | 't' | 'T') {
                    after.next();
                } else if k == 'e' || k == 'E' {
                    after.next();
                    while let Some(&d) = after.peek() {
                        if d.is_ascii_digit() {
                            after.next();
                        } else {
                            break;
                        }
                    }
                }
            }
            let remaining = after.collect::<String>();
            if remaining.is_empty() || remaining.chars().next().is_some_and(is_js_space) {
                i += 1;
                byte_pos += c.len_utf8();
                continue;
            }
        }
        let j = i + 1;
        if j >= chars.len() {
            i += 1;
            byte_pos += c.len_utf8();
            continue;
        }
        let mut name = String::new();
        let mut k = j;
        while k < chars.len() && {
            let ch = chars[k];
            ch.is_ascii_alphanumeric() || ch == ':' || ch == '_' || ch == '-'
        } {
            name.push(chars[k]);
            k += 1;
        }
        if name.is_empty()
            || !name
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphanumeric())
            || !name.chars().any(|ch| ch.is_ascii_alphabetic())
        {
            i += 1;
            byte_pos += c.len_utf8();
            continue;
        }
        if k < chars.len() && !is_js_space(chars[k]) {
            i += 1;
            byte_pos += c.len_utf8();
            continue;
        }
        if let Some(skill) = skills.get(&name) {
            let start = byte_pos;
            let end = byte_pos + c.len_utf8() + name.len();
            if start < mentions_from {
                i = k;
                byte_pos = end;
                continue;
            }
            mentions.push(Mention {
                name: name.clone(),
                skill: skill.clone(),
                start,
                end,
            });
            i = k;
            byte_pos = end;
            continue;
        }
        i += 1;
        byte_pos += c.len_utf8();
    }

    let last = mentions.last()?.clone();
    let mut annotated: HashSet<String> = HashSet::new();
    annotated.insert(last.name.clone());
    let mut prompt_with_inline_slashes = String::new();
    let mut cursor = 0;
    for mention in &mentions {
        prompt_with_inline_slashes.push_str(&prompt[cursor..mention.start]);
        prompt_with_inline_slashes.push('/');
        prompt_with_inline_slashes.push_str(&mention.name);
        if mention.skill.user_invocation_only == Some(true) && !annotated.contains(&mention.name) {
            prompt_with_inline_slashes
                .push_str(" [The user invoked this skill. Follow the instructions at: ");
            prompt_with_inline_slashes.push_str(&mention.skill.path);
            prompt_with_inline_slashes.push(']');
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
        command_text: format!("/{}{}", last.name, prompt[last.end..].trim_end()),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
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
        let skills = skill_map(vec!["implement"]);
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
        let skills = skill_map(vec!["review"]);
        let res = plan_claude_skill_dispatch("$review\nfocus on auth", &skills, 0).unwrap();
        assert_eq!(res.leading_text, None);
        assert_eq!(res.command_text, "/review\nfocus on auth");
    }
    #[test]
    fn dispatches_last_and_rewrites_earlier() {
        let skills = skill_map(vec!["review", "implement"]);
        let res =
            plan_claude_skill_dispatch("$review the diff, then $implement the fixes", &skills, 0)
                .unwrap();
        assert_eq!(
            res.leading_text,
            Some("/review the diff, then /implement the fixes".to_string())
        );
        assert_eq!(res.command_text, "/implement the fixes");
    }
    #[test]
    fn dispatches_currency_prefixed() {
        for symbol in ["€", "£", "¥", "₹", "₩", "₿", "🤑"] {
            let skills = skill_map(vec!["review", "implement", "2spec"]);
            let res = plan_claude_skill_dispatch(
                &format!("{symbol}review the diff, then {symbol}implement the fixes"),
                &skills,
                0,
            )
            .unwrap();
            assert_eq!(
                res.leading_text,
                Some("/review the diff, then /implement the fixes".to_string())
            );
            assert_eq!(res.command_text, "/implement the fixes");
            let res2 =
                plan_claude_skill_dispatch(&format!("{symbol}2spec for this"), &skills, 0).unwrap();
            assert_eq!(res2.leading_text, None);
            assert_eq!(res2.command_text, "/2spec for this");
            assert!(
                plan_claude_skill_dispatch(&format!("5{symbol}review {symbol}unknown"), &skills, 0)
                    .is_none()
            );
        }
    }
    #[test]
    fn ignores_currency_amounts() {
        let mut skills = skill_map(vec!["implement", "review", "2spec"]);
        for extra in ["20", "20k", "100M", "1e6"] {
            skills.insert(
                extra.to_string(),
                ClaudeSkillTarget {
                    path: skill_path(extra),
                    user_invocation_only: None,
                },
            );
        }
        for symbol in ["$", "€", "£", "¥", "₹", "₩", "₿", "🤑"] {
            let prompt = format!("pay {symbol}20 {symbol}20k {symbol}100M {symbol}1e6 tomorrow");
            assert!(plan_claude_skill_dispatch(&prompt, &skills, 0).is_none());
        }
    }
    #[test]
    fn bounds_user_only() {
        let mut skills = HashMap::new();
        skills.insert(
            "interrogate".to_string(),
            ClaudeSkillTarget {
                path: skill_path("interrogate"),
                user_invocation_only: Some(true),
            },
        );
        skills.insert(
            "implement".to_string(),
            ClaudeSkillTarget {
                path: skill_path("implement"),
                user_invocation_only: Some(true),
            },
        );
        let res = plan_claude_skill_dispatch(
            "$interrogate then $interrogate then $implement and $implement the fixes",
            &skills,
            0,
        )
        .unwrap();
        assert_eq!(
            res.leading_text,
            Some(format!(
                "/interrogate [The user invoked this skill. Follow the instructions at: {}] then /interrogate then /implement and /implement the fixes",
                skill_path("interrogate")
            ))
        );
        assert_eq!(res.command_text, "/implement the fixes");
    }
}
