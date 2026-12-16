//! Port of apps/server/src/workspace/IgnorePatterns.ts: gitignore-syntax matching
//! for `.ignore` files, run as an NFA over the path's UTF-8 bytes.

use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IgnoreDecision {
    Ignored,
    Included,
}

enum Token {
    Byte(u8),
    One,
    Class {
        negated: bool,
        ranges: Vec<(u8, u8)>,
    },
    Star,
    Any,
    /// A leading or inner `**` segment: nothing, or anything ending in `/`.
    Folders,
}

struct Pattern {
    tokens: Vec<Token>,
    negated: bool,
    folder_only: bool,
}

pub struct IgnoreFile {
    patterns: Vec<Pattern>,
}

fn parse_class(chars: &[u8], start: usize) -> Option<(Token, usize)> {
    let mut index = start + 1;
    let negated = matches!(chars.get(index), Some(b'!' | b'^'));
    if negated {
        index += 1;
    }
    let mut ranges = Vec::new();
    let mut first = true;
    while index < chars.len() {
        let mut char = chars[index];
        if char == b']' && !first {
            return Some((Token::Class { negated, ranges }, index));
        }
        if char == b'\\' && index + 1 < chars.len() {
            index += 1;
            char = chars[index];
        }
        if chars.get(index + 1) == Some(&b'-')
            && index + 2 < chars.len()
            && chars[index + 2] != b']'
        {
            index += 2;
            let mut last = chars[index];
            if last == b'\\' && index + 1 < chars.len() {
                index += 1;
                last = chars[index];
            }
            ranges.push((char, last));
        } else {
            ranges.push((char, char));
        }
        index += 1;
        first = false;
    }
    None
}

fn parse_line(raw_line: &str) -> Option<Pattern> {
    let mut line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
    // Trailing spaces are dropped unless escaped; `\\ ` escapes the backslash, not the space.
    while line.ends_with(' ') {
        let bytes = line.as_bytes();
        let backslashes = bytes[..bytes.len() - 1]
            .iter()
            .rev()
            .take_while(|byte| **byte == b'\\')
            .count();
        if backslashes % 2 == 1 {
            break;
        }
        line = &line[..line.len() - 1];
    }
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let negated = line.starts_with('!');
    if negated || line.starts_with("\\!") || line.starts_with("\\#") {
        line = &line[1..];
    }
    let folder_only = line.ends_with('/') && !line.ends_with("\\/");
    if folder_only {
        line = &line[..line.len() - 1];
    }
    if line.is_empty() {
        return None;
    }
    let anchored = line.as_bytes()[..line.len() - 1].contains(&b'/');
    if let Some(rest) = line.strip_prefix('/') {
        line = rest;
    }

    let chars = line.as_bytes();
    let mut tokens = if anchored {
        Vec::new()
    } else {
        vec![Token::Folders]
    };
    // A `[` that never closes leaves every later `[` unclosed too.
    let mut classes_close = true;
    let mut index = 0;
    while index < chars.len() {
        let char = chars[index];
        if char == b'*' && chars.get(index + 1) == Some(&b'*') {
            let at_segment_start = index == 0 || chars[index - 1] == b'/';
            let next = chars.get(index + 2);
            if at_segment_start && next == Some(&b'/') {
                tokens.push(Token::Folders);
                index += 3;
                continue;
            }
            if at_segment_start && next.is_none() {
                tokens.push(Token::Any);
                index += 2;
                continue;
            }
        }
        match char {
            b'*' => tokens.push(Token::Star),
            b'?' => tokens.push(Token::One),
            b'[' => {
                let parsed = if classes_close {
                    parse_class(chars, index)
                } else {
                    None
                };
                match parsed {
                    Some((token, end)) => {
                        tokens.push(token);
                        index = end;
                    }
                    None => {
                        classes_close = false;
                        tokens.push(Token::Byte(char));
                    }
                }
            }
            b'\\' if index + 1 < chars.len() => {
                index += 1;
                tokens.push(Token::Byte(chars[index]));
            }
            _ => tokens.push(Token::Byte(char)),
        }
        index += 1;
    }
    Some(Pattern {
        tokens,
        negated,
        folder_only,
    })
}

/// States are token positions; a `folders` token that consumed part of a segment
/// is tagged, since it may only finish after the next `/`.
fn matches(tokens: &[Token], path: &[u8]) -> bool {
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    enum State {
        At(usize),
        InSegment(usize),
    }
    let add = |set: &mut Vec<State>, seen: &mut HashSet<State>, mut position: usize| {
        while position <= tokens.len() && seen.insert(State::At(position)) {
            set.push(State::At(position));
            if !matches!(
                tokens.get(position),
                Some(Token::Star | Token::Any | Token::Folders)
            ) {
                return;
            }
            position += 1;
        }
    };
    let mut states = Vec::new();
    let mut seen = HashSet::new();
    add(&mut states, &mut seen, 0);
    for &char in path {
        let mut next = Vec::new();
        let mut next_seen = HashSet::new();
        for state in &states {
            let position = match *state {
                State::At(position) | State::InSegment(position) => position,
            };
            let Some(token) = tokens.get(position) else {
                continue;
            };
            match token {
                Token::Byte(expected) => {
                    if *expected == char {
                        add(&mut next, &mut next_seen, position + 1);
                    }
                }
                Token::One => {
                    if char != b'/' {
                        add(&mut next, &mut next_seen, position + 1);
                    }
                }
                Token::Class { negated, ranges } => {
                    let in_range = ranges
                        .iter()
                        .any(|(low, high)| *low <= char && char <= *high);
                    if char != b'/' && in_range != *negated {
                        add(&mut next, &mut next_seen, position + 1);
                    }
                }
                Token::Star => {
                    if char != b'/' {
                        add(&mut next, &mut next_seen, position);
                    }
                }
                Token::Any => add(&mut next, &mut next_seen, position),
                Token::Folders => {
                    if char == b'/' {
                        add(&mut next, &mut next_seen, position);
                    } else if next_seen.insert(State::InSegment(position)) {
                        next.push(State::InSegment(position));
                    }
                }
            }
        }
        if next.is_empty() {
            return false;
        }
        states = next;
    }
    states.contains(&State::At(tokens.len()))
}

impl IgnoreFile {
    pub fn parse(contents: &str) -> Self {
        IgnoreFile {
            patterns: contents.split('\n').filter_map(parse_line).collect(),
        }
    }

    /// The last pattern that matches decides; `None` when none does.
    pub fn decide(&self, relative_path: &str, is_folder: bool) -> Option<IgnoreDecision> {
        let path = relative_path.as_bytes();
        self.patterns
            .iter()
            .rev()
            .filter(|pattern| !pattern.folder_only || is_folder)
            .find(|pattern| matches(&pattern.tokens, path))
            .map(|pattern| {
                if pattern.negated {
                    IgnoreDecision::Included
                } else {
                    IgnoreDecision::Ignored
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decide(contents: &str, path: &str, folder: bool) -> Option<IgnoreDecision> {
        IgnoreFile::parse(contents).decide(path, folder)
    }

    #[test]
    fn matches_like_gitignore() {
        use IgnoreDecision::*;
        assert_eq!(decide("*.log", "a/b.log", false), Some(Ignored));
        assert_eq!(
            decide("*.log\n!keep.log", "keep.log", false),
            Some(Included)
        );
        assert_eq!(decide("/build", "build", true), Some(Ignored));
        assert_eq!(decide("/build", "x/build", true), None);
        assert_eq!(decide("out/", "out", false), None);
        assert_eq!(decide("out/", "out", true), Some(Ignored));
        assert_eq!(decide("a/**/b", "a/x/y/b", false), Some(Ignored));
        assert_eq!(decide("a/**/b", "a/b", false), Some(Ignored));
        assert_eq!(decide("a/**/bar", "a/xbar", false), None);
        assert_eq!(decide("docs/**", "docs/a/b", false), Some(Ignored));
        assert_eq!(decide("f[0-9].txt", "f3.txt", false), Some(Ignored));
        assert_eq!(decide("f[!0-9].txt", "f3.txt", false), None);
        assert_eq!(decide("f?.txt", "f/.txt", false), None);
        assert_eq!(decide("[[[[a", "[[[[a", false), Some(Ignored));
        assert_eq!(decide("a\\ ", "a ", false), Some(Ignored));
        assert_eq!(decide("a  ", "a", false), Some(Ignored));
        assert_eq!(decide("# c\n\\#c", "#c", false), Some(Ignored));
        assert_eq!(decide("é*", "éa", false), Some(Ignored));
        assert_eq!(decide("aé", "aé", false), Some(Ignored));
        assert_eq!(
            decide(&format!("{}b", "a*".repeat(40)), &"a".repeat(60), false),
            None
        );
    }
}
