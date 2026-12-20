#![allow(dead_code)]
//! Port of `packages/shared/src/inlineSkills.ts`.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::js_text::{is_js_space, js_trim};

/// `SKILL_TOKEN_REGEX`.
pub const SKILL_TOKEN_REGEX: &str = r"(^|\s)\p{Sc}(?![0-9][0-9_]*(?:[kKmMbBtT]|[eE][0-9]+)?(?:\s|$))(?=[a-zA-Z0-9:_-]*[a-zA-Z])([a-zA-Z0-9][a-zA-Z0-9:_-]*)(?=\s|$)";

/// `InlineSkill` (`Pick<ServerProviderSkill, "name" | "displayName">`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSkill {
    pub name: String,
    pub display_name: Option<String>,
}

/// The object `matchInlineSkills` yields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSkillMatch<'a> {
    pub start: usize,
    pub end: usize,
    pub skill: &'a InlineSkill,
    pub raw_text: String,
}

/// `formatProviderSkillDisplayName`.
pub fn format_provider_skill_display_name(name: &str, display_name: Option<&str>) -> String {
    match display_name
        .map(js_trim)
        .filter(|trimmed| !trimmed.is_empty())
    {
        Some(trimmed) => trimmed.to_owned(),
        None => name.to_owned(),
    }
}

fn is_currency_symbol(character: char) -> bool {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| match Regex::new(r"^\p{Sc}$") {
        Ok(regex) => regex,
        Err(_) => match Regex::new("$^") {
            Ok(regex) => regex,
            Err(_) => std::process::abort(),
        },
    });
    if character.is_ascii() {
        character == '$'
    } else {
        let mut buffer = [0u8; 4];
        REGEX.is_match(character.encode_utf8(&mut buffer))
    }
}

fn is_name_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, ':' | '_' | '-')
}

fn is_money_amount(characters: &[char], start: usize) -> bool {
    let Some(&first) = characters.get(start) else {
        return false;
    };
    if !first.is_ascii_digit() {
        return false;
    }
    let mut index = start + 1;
    while characters
        .get(index)
        .is_some_and(|character| character.is_ascii_digit() || *character == '_')
    {
        index += 1;
    }
    match characters.get(index) {
        Some('k' | 'K' | 'm' | 'M' | 'b' | 'B' | 't' | 'T') => index += 1,
        Some('e' | 'E') => {
            let mut exponent = index + 1;
            let digit_start = exponent;
            while characters
                .get(exponent)
                .is_some_and(|character| character.is_ascii_digit())
            {
                exponent += 1;
            }
            if exponent > digit_start {
                index = exponent;
            }
        }
        _ => {}
    }
    index == characters.len() || characters.get(index).is_some_and(|c| is_js_space(*c))
}

/// `matchInlineSkills`: JS-style matches of `$name` in text, preserving UTF-16 offsets.
pub fn match_inline_skills<'a>(text: &str, skills: &'a [InlineSkill]) -> Vec<InlineSkillMatch<'a>> {
    let characters: Vec<char> = text.chars().collect();
    let mut utf16_offsets = Vec::with_capacity(characters.len() + 1);
    let mut offset = 0usize;
    for character in &characters {
        utf16_offsets.push(offset);
        offset += character.len_utf16();
    }
    utf16_offsets.push(offset);

    let mut matches = Vec::new();
    let mut cache: HashMap<String, Option<usize>> = HashMap::new();
    let mut index = 0usize;
    while index < characters.len() {
        let preceded_by_boundary = index == 0 || is_js_space(characters[index - 1]);
        if !preceded_by_boundary || !is_currency_symbol(characters[index]) {
            index += 1;
            continue;
        }
        let name_start = index + 1;
        if is_money_amount(&characters, name_start) {
            index += 1;
            continue;
        }
        let Some(&first) = characters.get(name_start) else {
            index += 1;
            continue;
        };
        if !first.is_ascii_alphanumeric() {
            index += 1;
            continue;
        }
        let mut name_end = name_start;
        let mut has_letter = false;
        while characters
            .get(name_end)
            .is_some_and(|character| is_name_character(*character))
        {
            has_letter |= characters[name_end].is_ascii_alphabetic();
            name_end += 1;
        }
        let ends_at_boundary = name_end == characters.len()
            || characters
                .get(name_end)
                .is_some_and(|character| is_js_space(*character));
        if !has_letter || !ends_at_boundary {
            index += 1;
            continue;
        }
        let name: String = characters[name_start..name_end].iter().collect();
        let skill_index = *cache
            .entry(name.clone())
            .or_insert_with(|| skills.iter().position(|skill| skill.name == name));
        if let Some(skill_index) = skill_index {
            matches.push(InlineSkillMatch {
                start: utf16_offsets[index],
                end: utf16_offsets[name_end],
                skill: &skills[skill_index],
                raw_text: format!("${name}"),
            });
        }
        index = name_end;
    }
    matches
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn skill(name: &str, display_name: Option<&str>) -> InlineSkill {
        InlineSkill {
            name: name.to_owned(),
            display_name: display_name.map(str::to_owned),
        }
    }

    #[test]
    fn format_provider_skill_display_name_cases() {
        for (name, label) in [
            ("mca_lab_status", "mca_lab_status"),
            (
                "frontend-design:frontend-design",
                "frontend-design:frontend-design",
            ),
            ("superpowers:brainstorming", "superpowers:brainstorming"),
            ("DesignSync", "DesignSync"),
        ] {
            assert_eq!(format_provider_skill_display_name(name, None), label);
        }
        assert_eq!(
            format_provider_skill_display_name("gh-fix-ci", Some(" Fix CI ")),
            "Fix CI"
        );
    }

    #[test]
    fn match_inline_skills_preserves_offsets_identity_precedence_and_unknowns() {
        let first = skill("design", Some("Design"));
        let duplicate = skill("design", Some("Other design"));
        let namespaced = skill("pdf:pdf", None);
        let skills = [first.clone(), duplicate, namespaced.clone()];
        let matches = match_inline_skills(
            "Use $design then $missing and $pdf:pdf, $pdf:pdf $design",
            &skills,
        );
        assert_eq!(
            matches,
            vec![
                InlineSkillMatch {
                    start: 4,
                    end: 11,
                    skill: &skills[0],
                    raw_text: "$design".to_owned(),
                },
                InlineSkillMatch {
                    start: 40,
                    end: 48,
                    skill: &skills[2],
                    raw_text: "$pdf:pdf".to_owned(),
                },
                InlineSkillMatch {
                    start: 49,
                    end: 56,
                    skill: &skills[0],
                    raw_text: "$design".to_owned(),
                },
            ]
        );
        assert!(std::ptr::eq(matches[0].skill, &skills[0]));
        assert!(std::ptr::eq(matches[1].skill, &skills[2]));
        assert!(std::ptr::eq(matches[2].skill, &skills[0]));
    }

    #[test]
    fn match_inline_skills_ignores_money_and_non_boundary_tokens() {
        let skills = [skill("2spec", None), skill("20k", None)];
        let text = "pay $20 tomorrow, use $2spec and 5$2spec";
        let matches = match_inline_skills(text, &skills);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].raw_text, "$2spec");
        assert_eq!(matches[0].start, text.find("$2spec").unwrap());
    }
}
