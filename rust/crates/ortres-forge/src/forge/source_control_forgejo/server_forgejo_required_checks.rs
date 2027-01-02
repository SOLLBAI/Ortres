#![allow(dead_code)]

//! Port of `packages/source-control-forgejo/src/server/forgejoRequiredChecks.ts`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// `ForgejoBranchStatusChecks`: the governing protection rule reported by the branch endpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgejoBranchStatusChecks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_status_check: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_check_contexts: Option<Vec<String>>,
}

/// `UNSUPPORTED_GLOB`: kept for callers that still ask whether a pattern is plain.
pub const UNSUPPORTED_GLOB: &[char] = &['[', ']', '{', '}', '\\'];

#[derive(Clone, Debug)]
enum CharTest {
    Any,
    Literal(char),
    Range { low: u32, high: u32, negated: bool },
    Set { members: Vec<char>, negated: bool },
}

impl CharTest {
    fn matches(&self, character: char) -> bool {
        match self {
            Self::Any => true,
            Self::Literal(expected) => character == *expected,
            Self::Range { low, high, negated } => {
                ((*low..=*high).contains(&(character as u32))) != *negated
            }
            Self::Set { members, negated } => members.contains(&character) != *negated,
        }
    }
}

#[derive(Clone, Debug)]
enum GlobNode {
    Char(CharTest),
    Star,
    Alt(Vec<Vec<GlobNode>>),
}

#[derive(Clone, Debug)]
enum GlobState {
    Char(CharTest, usize),
    Star(usize),
    Split(Vec<usize>),
    Match,
}

/// A glob compiled to a state set rather than a regex, so a pattern full of `*` cannot backtrack
/// and stall the event loop.
#[derive(Clone, Debug)]
pub struct CompiledGlob {
    states: Vec<GlobState>,
    start: usize,
}

impl CompiledGlob {
    fn add(states: &mut Vec<GlobState>, state: GlobState) -> usize {
        states.push(state);
        states.len() - 1
    }

    fn compile_sequence(states: &mut Vec<GlobState>, sequence: &[GlobNode], next: usize) -> usize {
        let mut target = next;
        for node in sequence.iter().rev() {
            target = match node {
                GlobNode::Char(test) => Self::add(states, GlobState::Char(test.clone(), target)),
                GlobNode::Star => Self::add(states, GlobState::Star(target)),
                GlobNode::Alt(options) => {
                    let next = options
                        .iter()
                        .map(|option| Self::compile_sequence(states, option, target))
                        .collect();
                    Self::add(states, GlobState::Split(next))
                }
            };
        }
        target
    }

    fn closure(&self, seeds: &[usize]) -> std::collections::HashSet<usize> {
        use std::collections::HashSet;
        let mut reached = HashSet::new();
        let mut pending = seeds.to_vec();
        while let Some(index) = pending.pop() {
            if !reached.insert(index) {
                continue;
            }
            match &self.states[index] {
                GlobState::Split(next) => pending.extend(next),
                GlobState::Star(next) => pending.push(*next),
                _ => {}
            }
        }
        reached
    }

    pub fn matches(&self, name: &str) -> bool {
        let mut current = self.closure(&[self.start]);
        for character in name.chars() {
            let mut next = Vec::new();
            for &index in &current {
                match &self.states[index] {
                    GlobState::Star(_) => next.push(index),
                    GlobState::Char(test, target) if test.matches(character) => {
                        next.push(*target);
                    }
                    _ => {}
                }
            }
            if next.is_empty() {
                return false;
            }
            current = self.closure(&next);
        }
        current.contains(&0)
    }
}

enum ParsedGlob {
    Nodes(Vec<GlobNode>),
    Invalid,
    Unsupported,
}

struct GlobParser {
    chars: Vec<char>,
    index: usize,
    supported: bool,
    nested: bool,
}

impl GlobParser {
    fn peek(&self, offset: usize) -> Option<char> {
        self.chars.get(self.index + offset).copied()
    }

    fn next(&mut self) -> Option<char> {
        let character = self.chars.get(self.index).copied()?;
        self.index += 1;
        Some(character)
    }

    fn char_class(&mut self) -> Option<CharTest> {
        let negated = self.peek(0) == Some('!');
        if negated {
            self.index += 1;
        }
        if self.peek(1) == Some('-') {
            let low = self.peek(0)?;
            let high = self.peek(2)?;
            if self.peek(3) != Some(']') {
                return None;
            }
            let (low_code, high_code) = (low as u32, high as u32);
            if high_code < low_code {
                return None;
            }
            self.index += 4;
            return Some(CharTest::Range {
                low: low_code,
                high: high_code,
                negated,
            });
        }
        let mut members = Vec::new();
        loop {
            let mut character = self.next()?;
            if character == ']' {
                break;
            }
            if character == '\\' {
                character = self.next()?;
            }
            if !members.contains(&character) {
                members.push(character);
            }
        }
        (!members.is_empty()).then_some(CharTest::Set { members, negated })
    }

    fn sequence(&mut self, in_braces: bool) -> Option<Vec<GlobNode>> {
        let mut nodes = Vec::new();
        while let Some(character) = self.peek(0) {
            if in_braces && (character == ',' || character == '}') {
                break;
            }
            self.index += 1;
            match character {
                '*' => nodes.push(GlobNode::Star),
                '?' => nodes.push(GlobNode::Char(CharTest::Any)),
                '[' => nodes.push(GlobNode::Char(self.char_class()?)),
                '{' => {
                    // Not evaluated, which also bounds the recursion below and in compile.
                    if in_braces {
                        self.nested = true;
                        return None;
                    }
                    let mut options = Vec::new();
                    loop {
                        let option = self.sequence(true)?;
                        // gobwas v0.2.3 mismatches these: `{Lint*,Build}` only matches names of
                        // Build's width.
                        if option.is_empty()
                            || option.iter().any(|node| matches!(node, GlobNode::Star))
                        {
                            self.supported = false;
                        }
                        options.push(option);
                        // gobwas closes braces still open at the end of the pattern.
                        if self.next() != Some(',') {
                            break;
                        }
                    }
                    nodes.push(GlobNode::Alt(options));
                }
                '\\' => {
                    if let Some(escaped) = self.next() {
                        nodes.push(GlobNode::Char(CharTest::Literal(escaped)));
                    }
                }
                other => nodes.push(GlobNode::Char(CharTest::Literal(other))),
            }
        }
        Some(nodes)
    }
}

fn parse_glob(glob: &str) -> ParsedGlob {
    let mut parser = GlobParser {
        chars: glob.chars().collect(),
        index: 0,
        supported: true,
        nested: false,
    };
    let nodes = parser.sequence(false);
    if parser.nested {
        return ParsedGlob::Unsupported;
    }
    match nodes {
        None => ParsedGlob::Invalid,
        Some(_) if !parser.supported => ParsedGlob::Unsupported,
        Some(nodes) => ParsedGlob::Nodes(nodes),
    }
}

/// `compileGlob`: Forgejo compiles each context with gobwas/glob v0.2.3 and no separator, and skips
/// one that does not compile. `*` and `**` match any run of characters, `/` included, `?` one
/// character, `[abc]` or `[a-z]` one character of the class (`[!...]` negates it), `{a,b}` any
/// alternative, and `\` escapes the next character. `,` and `}` are literal outside braces.
pub fn compile_glob(glob: &str) -> Result<Option<CompiledGlob>, ()> {
    match parse_glob(glob) {
        ParsedGlob::Nodes(nodes) => {
            let mut states = vec![GlobState::Match];
            let start = CompiledGlob::compile_sequence(&mut states, &nodes, 0);
            Ok(Some(CompiledGlob { states, start }))
        }
        ParsedGlob::Invalid => Ok(None),
        ParsedGlob::Unsupported => Err(()),
    }
}

/// `matchesContext`: linear glob match where `*` and `**` match any run of characters (including
/// `/`) and `?` matches one character, including classes, braces and escapes.
pub fn matches_context(glob: &str, name: &str) -> bool {
    compile_glob(glob)
        .ok()
        .flatten()
        .is_some_and(|compiled| compiled.matches(name))
}

fn unique_contexts(contexts: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut unique = Vec::new();
    for context in contexts {
        if seen.insert(context.clone()) {
            unique.push(context.clone());
        }
    }
    unique
}

fn check_name(check: &Value) -> &str {
    check.get("name").and_then(Value::as_str).unwrap_or("")
}

/// `markRequiredForgejoChecks`: marks checks matching enabled required patterns as `required`,
/// appends pending entries for missing patterns, and refuses patterns it cannot evaluate with a
/// pending entry instead of passing them.
pub fn mark_required_forgejo_checks(
    checks: &[Value],
    branch: &ForgejoBranchStatusChecks,
) -> Vec<Value> {
    let contexts: Vec<String> = if branch.enable_status_check == Some(true) {
        branch.status_check_contexts.clone().unwrap_or_default()
    } else {
        Vec::new()
    };
    if contexts.is_empty() {
        return checks.to_vec();
    }
    let compiled: Vec<(String, Result<Option<CompiledGlob>, ()>)> = unique_contexts(&contexts)
        .into_iter()
        .map(|pattern| {
            let matches = compile_glob(&pattern);
            (pattern, matches)
        })
        .collect();
    let unsupported: Vec<String> = compiled
        .iter()
        .filter(|(_, matches)| matches.is_err())
        .map(|(pattern, _)| pattern.clone())
        .collect();
    if !unsupported.is_empty() {
        // Keep all observed checks gating, but never pass a policy we cannot evaluate.
        let mut result = checks.to_vec();
        result.extend(unsupported.into_iter().map(|name| {
            json!({
                "name": name,
                "status": "pending",
                "description": "Required check pattern cannot be evaluated.",
                "url": null,
            })
        }));
        return result;
    }
    let globs: Vec<(String, CompiledGlob)> = compiled
        .into_iter()
        .filter_map(|(pattern, matches)| matches.ok().flatten().map(|glob| (pattern, glob)))
        .collect();
    if globs.is_empty() {
        return checks.to_vec();
    }
    let marked: Vec<Value> = checks
        .iter()
        .map(|check| {
            if globs
                .iter()
                .any(|(_, glob)| glob.matches(check_name(check)))
            {
                let mut object: Map<String, Value> = check.as_object().cloned().unwrap_or_default();
                object.insert("required".to_string(), Value::Bool(true));
                Value::Object(object)
            } else {
                check.clone()
            }
        })
        .collect();
    // Forgejo keeps an unmatched required pattern pending, including wildcards.
    let mut missing = Vec::new();
    for (name, glob) in globs {
        if !name.trim().is_empty() && !checks.iter().any(|check| glob.matches(check_name(check))) {
            missing.push(json!({
                "name": name,
                "status": "pending",
                "description": null,
                "url": null,
                "required": true,
            }));
        }
    }
    let mut result = marked;
    result.extend(missing);
    result
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn branch(enabled: bool, contexts: Option<&[&str]>) -> ForgejoBranchStatusChecks {
        ForgejoBranchStatusChecks {
            enable_status_check: Some(enabled),
            status_check_contexts: contexts.map(|contexts| {
                contexts
                    .iter()
                    .map(|context| (*context).to_string())
                    .collect()
            }),
        }
    }

    fn check(name: &str) -> Value {
        json!({"name": name, "status": "completed", "description": "ok", "url": "https://example.com"})
    }

    #[test]
    fn disabled_or_empty_contexts_leave_checks_untouched() {
        let checks = vec![check("build")];
        assert_eq!(
            mark_required_forgejo_checks(&checks, &branch(false, Some(&["build"]))),
            checks
        );
        assert_eq!(
            mark_required_forgejo_checks(&checks, &branch(true, None)),
            checks
        );
        assert_eq!(
            mark_required_forgejo_checks(&checks, &branch(true, Some(&[]))),
            checks
        );
        let default = ForgejoBranchStatusChecks::default();
        assert_eq!(mark_required_forgejo_checks(&checks, &default), checks);
    }

    #[test]
    fn glob_matching_handles_star_question_and_slash() {
        assert!(matches_context("build", "build"));
        assert!(!matches_context("build", "builds"));
        assert!(matches_context("build?", "build1"));
        assert!(!matches_context("build?", "build"));
        assert!(matches_context("build*", "build-and-test"));
        assert!(matches_context("*test*", "unit-test-job"));
        assert!(matches_context("**test**", "unit/test/job"));
        assert!(matches_context("a*b*c", "a-x-b-y-c"));
        assert!(matches_context("*", ""));
        assert!(matches_context("**", "anything/at/all"));
        assert!(!matches_context("a*b", "a-b-c"));
        assert!(matches_context("build/*", "build/lint"));
        assert!(matches_context("*", "literal*name"));
        assert!(!matches_context("", "x"));
        assert!(matches_context("", ""));
    }

    #[test]
    fn marks_matching_checks_and_appends_unmatched_patterns() {
        let checks = vec![check("build"), check("unit-test"), check("other")];
        let result = mark_required_forgejo_checks(
            &checks,
            &branch(true, Some(&["build", "unit-*", "lint", "build"])),
        );
        assert_eq!(result.len(), 4);
        assert_eq!(result[0]["required"], true);
        assert_eq!(result[1]["required"], true);
        assert!(result[2].get("required").is_none());
        assert_eq!(
            result[3],
            json!({"name": "lint", "status": "pending", "description": null, "url": null, "required": true})
        );
    }

    #[test]
    fn skips_blank_missing_contexts() {
        let checks = vec![check("build")];
        let result = mark_required_forgejo_checks(&checks, &branch(true, Some(&["build", "  "])));
        assert_eq!(result.len(), 1);
        assert_eq!(result[0]["name"], "build");
        assert_eq!(result[0]["required"], true);
    }

    #[test]
    fn brace_and_class_patterns_match_and_mark_checks_required() {
        assert!(matches_context("ci/{build,test}", "ci/test"));
        assert!(!matches_context("ci/{build,test}", "ci/lint"));
        assert!(matches_context("ci/build-[0-9]", "ci/build-1"));
        assert!(!matches_context("ci/build-[0-9]", "ci/build-a"));
        assert!(matches_context("ci/[!a-c]uild", "ci/zuild"));
        assert!(!matches_context("ci/[!a-c]uild", "ci/built"));
        let checks = vec![
            check("ci/build"),
            check("ci/test"),
            check("ci/build-2"),
            check("ci/lint"),
        ];
        let result = mark_required_forgejo_checks(
            &checks,
            &branch(true, Some(&["ci/{build,test}", "ci/build-[0-9]"])),
        );
        assert_eq!(result.len(), 4);
        assert_eq!(result[0]["required"], true);
        assert_eq!(result[1]["required"], true);
        assert_eq!(result[2]["required"], true);
        assert!(result[3].get("required").is_none());
    }

    #[test]
    fn unsupported_glob_patterns_are_reported_pending_and_not_applied() {
        let checks = vec![check("build")];
        let result = mark_required_forgejo_checks(
            &checks,
            &branch(
                true,
                Some(&["build", "{a,{b,c}}", "{*,a}", "{*,a}", "{a,}", "[unclosed"]),
            ),
        );
        assert_eq!(result.len(), 4);
        assert_eq!(result[0], checks[0]);
        assert_eq!(
            result[1],
            json!({
                "name": "{a,{b,c}}",
                "status": "pending",
                "description": "Required check pattern cannot be evaluated.",
                "url": null,
            })
        );
        assert_eq!(result[2]["name"], "{*,a}");
        assert_eq!(result[3]["name"], "{a,}");
    }

    #[test]
    fn deserializes_branch_fields_and_optional_globs() {
        let parsed: ForgejoBranchStatusChecks = serde_json::from_value(
            json!({"enable_status_check": true, "status_check_contexts": ["build", "test*"]}),
        )
        .unwrap();
        assert_eq!(parsed.enable_status_check, Some(true));
        assert_eq!(
            parsed.status_check_contexts,
            Some(vec!["build".to_string(), "test*".to_string()])
        );
        let empty: ForgejoBranchStatusChecks = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty.enable_status_check, None);
        assert_eq!(empty.status_check_contexts, None);
        assert_eq!(UNSUPPORTED_GLOB, &['[', ']', '{', '}', '\\']);
    }
}
