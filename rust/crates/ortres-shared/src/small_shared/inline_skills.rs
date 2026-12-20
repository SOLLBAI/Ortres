#![allow(dead_code)]

//! Port of `packages/shared/src/inlineSkills.ts`.

use std::sync::OnceLock;

use regex::Regex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSkill {
    pub name: String,
    pub display_name: Option<String>,
}

impl AsRef<InlineSkill> for InlineSkill {
    fn as_ref(&self) -> &InlineSkill {
        self
    }
}

/// `formatProviderSkillDisplayName`: trimmed display name, else the skill name.
pub fn format_provider_skill_display_name(skill: &InlineSkill) -> String {
    skill
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|display_name| !display_name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| skill.name.clone())
}

pub const SKILL_TOKEN_REGEX: &str = r"(^|\s)\p{Sc}(?![0-9][0-9_]*(?:[kKmMbBtT]|[eE][0-9]+)?(?:\s|$))(?=[a-zA-Z0-9:_-]*[a-zA-Z])([a-zA-Z0-9][a-zA-Z0-9:_-]*)(?=\s|$)";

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

fn is_name_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, ':' | '_' | '-')
}

fn is_currency_symbol(character: char) -> bool {
    static CURRENCY: OnceLock<Option<Regex>> = OnceLock::new();
    let regex = CURRENCY.get_or_init(|| Regex::new(r"^\p{Sc}$").ok());
    regex
        .as_ref()
        .is_some_and(|regex| regex.is_match(character.encode_utf8(&mut [0; 4])))
}

fn amount_follows(rest: &str) -> bool {
    if !rest
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_digit())
    {
        return false;
    }
    let mut after_digits = rest;
    for character in rest.chars() {
        if character.is_ascii_digit() || character == '_' {
            let len = character.len_utf8();
            after_digits = &after_digits[len..];
        } else {
            break;
        }
    }
    let mut tail = after_digits.chars();
    match tail.next() {
        Some('k' | 'K' | 'm' | 'M' | 'b' | 'B' | 't' | 'T') => tail.next().is_none_or(is_js_space),
        Some('e' | 'E') => {
            let mut rest = tail.as_str();
            let mut digits = 0usize;
            while let Some(next) = rest.chars().next() {
                if next.is_ascii_digit() {
                    digits += 1;
                    rest = &rest[next.len_utf8()..];
                } else {
                    break;
                }
            }
            digits > 0 && rest.chars().next().is_none_or(is_js_space)
        }
        Some(character) if is_js_space(character) => true,
        None => true,
        _ => false,
    }
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// `matchInlineSkills`: `$name` tokens with a letter, not numeric amounts; first matching skill
/// wins when names repeat. Offsets are UTF-16 code units, like JavaScript match indices.
pub fn match_inline_skills<'a, Skill: AsRef<InlineSkill>>(
    text: &str,
    skills: &'a [Skill],
) -> Vec<(usize, usize, &'a Skill, String)> {
    let mut matches = Vec::new();
    let mut index = 0usize;
    while index < text.len() {
        let candidate = if index == 0 {
            Some((0usize, 0usize))
        } else {
            let character = text[index..].chars().next();
            character
                .filter(|character| is_js_space(*character))
                .map(|character| (index + character.len_utf8(), index))
        };
        let Some((currency_start, _whitespace_start)) = candidate else {
            let Some(character) = text[index..].chars().next() else {
                break;
            };
            index += character.len_utf8();
            continue;
        };
        let Some(currency) = text[currency_start..].chars().next() else {
            break;
        };
        if !is_currency_symbol(currency) {
            index += 1;
            continue;
        }
        let after_currency = currency_start + currency.len_utf8();
        let rest = &text[after_currency..];
        if amount_follows(rest) {
            index += 1;
            continue;
        }
        let mut name_end = None;
        let mut has_letter = false;
        for (offset, character) in rest.char_indices() {
            if is_name_char(character) {
                if character.is_ascii_alphabetic() {
                    has_letter = true;
                }
                name_end = Some(after_currency + offset + character.len_utf8());
            } else {
                break;
            }
        }
        let Some(token_end) = name_end else {
            index += 1;
            continue;
        };
        let token = &text[after_currency..token_end];
        let starts_alnum = token
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphanumeric());
        let ends_ok = text[token_end..].chars().next().is_none_or(is_js_space);
        if !starts_alnum || !has_letter || !ends_ok {
            index += 1;
            continue;
        }
        index = token_end;
        let Some(skill) = skills.iter().find(|skill| skill.as_ref().name == token) else {
            continue;
        };
        matches.push((
            utf16_len(&text[..currency_start]),
            utf16_len(&text[..token_end]),
            skill,
            format!("${token}"),
        ));
    }
    matches
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn skill(name: &str) -> InlineSkill {
        InlineSkill {
            name: name.to_owned(),
            display_name: None,
        }
    }

    #[test]
    fn shows_a_skill_name_when_the_provider_sets_no_display_name() {
        for name in [
            "mca_lab_status",
            "frontend-design:frontend-design",
            "superpowers:brainstorming",
            "DesignSync",
        ] {
            assert_eq!(format_provider_skill_display_name(&skill(name)), name);
        }
    }

    #[test]
    fn prefers_the_trimmed_provider_display_name() {
        let value = InlineSkill {
            name: "gh-fix-ci".to_owned(),
            display_name: Some(" Fix CI ".to_owned()),
        };
        assert_eq!(format_provider_skill_display_name(&value), "Fix CI");
    }

    #[test]
    fn preserves_offsets_identity_precedence_and_unknown_tokens() {
        let first = InlineSkill {
            name: "design".to_owned(),
            display_name: Some("Design".to_owned()),
        };
        let duplicate = InlineSkill {
            name: "design".to_owned(),
            display_name: Some("Other design".to_owned()),
        };
        let namespaced = skill("pdf:pdf");
        let skills = vec![first.clone(), duplicate, namespaced.clone()];
        let text = "Use $design then $missing and $pdf:pdf, $pdf:pdf $design";
        let matches = match_inline_skills(text, &skills);
        assert_eq!(
            matches
                .iter()
                .map(|(start, end, skill, raw)| (*start, *end, skill.name.clone(), raw.clone()))
                .collect::<Vec<_>>(),
            vec![
                (4, 11, "design".to_owned(), "$design".to_owned()),
                (40, 48, "pdf:pdf".to_owned(), "$pdf:pdf".to_owned()),
                (49, 56, "design".to_owned(), "$design".to_owned()),
            ]
        );
        assert!(std::ptr::eq(matches[0].2, &skills[0]));
        assert!(std::ptr::eq(matches[1].2, &skills[2]));
        assert!(std::ptr::eq(matches[2].2, &skills[0]));
    }

    #[test]
    fn ignores_currency_amounts_and_trailing_punctuation() {
        let design = skill("design");
        let skills = vec![design];
        assert!(match_inline_skills("$5", &skills).is_empty());
        assert!(match_inline_skills("$5k", &skills).is_empty());
        assert!(match_inline_skills("$5e2", &skills).is_empty());
        assert_eq!(match_inline_skills("$design!", &skills).len(), 0);
        assert_eq!(match_inline_skills("$design", &skills).len(), 1);
        assert_eq!(match_inline_skills("$5x", &skills).len(), 0);
    }
}
