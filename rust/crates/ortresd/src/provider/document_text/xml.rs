//! A strict reader for XML 1.0 and 1.1 without namespaces. It accepts what the `saxes` parser of
//! `apps/server/src/provider/documentTextWorker.ts` accepts: a document type declaration is passed
//! over and never read, so an entity that it declares stays unknown, and an unknown entity is an
//! error. No recursion: the caller bounds the depth.

use std::collections::{HashMap, HashSet};

/// One tag can hold millions of them, and Node's worker would run out of memory first.
const MAX_ATTRIBUTES: usize = 2_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XmlError {
    Invalid,
    TooManyAttributes,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// Names keep their prefixes. No name comes twice.
    Start {
        name: &'a str,
        attributes: Vec<(&'a str, String)>,
    },
    /// Text up to the next markup, or a CDATA section. The white space beside the root counts too.
    Text(String),
    End,
}

pub struct Reader<'a> {
    source: &'a str,
    at: usize,
    version_1_1: bool,
    /// Beside the five of XML.
    entities: Option<&'a HashMap<String, String>>,
    open: Vec<&'a str>,
    attributes: usize,
    saw_root: bool,
    saw_document_type: bool,
    declaration_possible: bool,
    /// Behind a `<`.
    in_markup: bool,
    closes_itself: bool,
}

type Read<T> = Result<T, XmlError>;

impl<'a> Reader<'a> {
    pub fn new(source: &'a str, entities: Option<&'a HashMap<String, String>>) -> Self {
        let text = source.strip_prefix('\u{feff}').unwrap_or(source);
        let start = text.trim_start_matches([' ', '\t', '\n', '\r']);
        Self {
            source,
            at: source.len() - start.len(),
            version_1_1: false,
            entities,
            open: Vec::new(),
            attributes: 0,
            saw_root: false,
            saw_document_type: false,
            declaration_possible: start.len() == text.len(),
            in_markup: false,
            closes_itself: false,
        }
    }

    /// `None` at the end of a well-formed document.
    pub fn next_event(&mut self) -> Read<Option<Event<'a>>> {
        if std::mem::take(&mut self.closes_itself) {
            return Ok(Some(Event::End));
        }
        loop {
            if !self.in_markup {
                let text = self.text()?;
                if !text.is_empty() {
                    return Ok(Some(Event::Text(text)));
                }
                if !self.in_markup {
                    let complete = self.saw_root && self.open.is_empty();
                    return if complete {
                        Ok(None)
                    } else {
                        Err(XmlError::Invalid)
                    };
                }
            }
            self.in_markup = false;
            if let Some(event) = self.markup()? {
                return Ok(Some(event));
            }
        }
    }

    /// The next character, with every line end as a line feed; `None` at the end.
    fn next(&mut self) -> Read<Option<char>> {
        let rest = &self.source[self.at..];
        let Some(char) = rest.chars().next() else {
            return Ok(None);
        };
        self.at += char.len_utf8();
        let char = match char {
            '\r' => {
                let rest = &self.source[self.at..];
                if rest.starts_with('\n') {
                    self.at += 1;
                } else if self.version_1_1 && rest.starts_with('\u{85}') {
                    self.at += '\u{85}'.len_utf8();
                }
                '\n'
            }
            '\t' | '\n' => char,
            '\u{85}' | '\u{2028}' if self.version_1_1 => '\n',
            '\u{7f}'..='\u{9f}' if self.version_1_1 => return Err(XmlError::Invalid),
            '\0'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => return Err(XmlError::Invalid),
            _ => char,
        };
        Ok(Some(char))
    }

    fn some(&mut self) -> Read<char> {
        self.next()?.ok_or(XmlError::Invalid)
    }

    fn expect(&mut self, expected: char) -> Read<()> {
        if self.some()? == expected {
            Ok(())
        } else {
            Err(XmlError::Invalid)
        }
    }

    /// The first character behind the white space.
    fn behind_space(&mut self) -> Read<char> {
        loop {
            let char = self.some()?;
            if !is_space(char) {
                return Ok(char);
            }
        }
    }

    /// The name from here on, possibly empty, and the character behind it.
    fn name(&mut self) -> Read<(&'a str, char)> {
        let start = self.at;
        loop {
            let end = self.at;
            let char = self.some()?;
            if !is_name_char(char) {
                return Ok((&self.source[start..end], char));
            }
        }
    }

    fn text(&mut self) -> Read<String> {
        let mut text = String::new();
        let mut brackets = 0_usize;
        while let Some(char) = self.next()? {
            if char == '<' {
                self.in_markup = true;
                break;
            }
            if self.open.is_empty() && !is_space(char) || char == '>' && brackets >= 2 {
                return Err(XmlError::Invalid);
            }
            brackets = if char == ']' { brackets + 1 } else { 0 };
            if char == '&' {
                self.entity(&mut text)?;
            } else {
                text.push(char);
            }
        }
        Ok(text)
    }

    fn entity(&mut self, text: &mut String) -> Read<()> {
        let mut name = String::new();
        loop {
            match self.some()? {
                ';' => break,
                char => name.push(char),
            }
        }
        if let Some(number) = name.strip_prefix('#') {
            let code = match number.strip_prefix('x') {
                Some(digits) => parse_code(digits, 16),
                None => parse_code(number, 10),
            };
            let char = code.and_then(char::from_u32);
            let char = char.filter(|char| self.may_refer_to(*char));
            text.push(char.ok_or(XmlError::Invalid)?);
            return Ok(());
        }
        text.push_str(match name.as_str() {
            "amp" => "&",
            "gt" => ">",
            "lt" => "<",
            "quot" => "\"",
            "apos" => "'",
            _ => {
                let entity = self.entities.and_then(|entities| entities.get(&name));
                entity.ok_or(XmlError::Invalid)?
            }
        });
        Ok(())
    }

    fn may_refer_to(&self, char: char) -> bool {
        match char {
            '\t' | '\n' | '\r' => true,
            '\u{1}'..='\u{1f}' => self.version_1_1,
            '\0' | '\u{fffe}' | '\u{ffff}' => false,
            _ => true,
        }
    }

    /// What follows a `<`; `None` for markup without content.
    fn markup(&mut self) -> Read<Option<Event<'a>>> {
        let declaration_possible = std::mem::take(&mut self.declaration_possible);
        let start = self.at;
        match self.some()? {
            '/' => self.close_tag().map(Some),
            '?' => {
                self.instruction(declaration_possible)?;
                Ok(None)
            }
            '!' => {
                if self.skips("--") {
                    self.comment()?;
                    Ok(None)
                } else if self.skips("[CDATA[") {
                    self.character_data().map(Some)
                } else if self.skips("DOCTYPE") {
                    self.document_type()?;
                    Ok(None)
                } else {
                    Err(XmlError::Invalid)
                }
            }
            char if is_name_start(char) => {
                self.at = start;
                self.open_tag().map(Some)
            }
            _ => Err(XmlError::Invalid),
        }
    }

    fn skips(&mut self, expected: &str) -> bool {
        let found = self.source[self.at..].starts_with(expected);
        if found {
            self.at += expected.len();
        }
        found
    }

    fn open_tag(&mut self) -> Read<Event<'a>> {
        let (name, mut next) = self.name()?;
        if self.saw_root && self.open.is_empty() {
            return Err(XmlError::Invalid);
        }
        self.saw_root = true;
        let mut attributes = Vec::new();
        loop {
            match next {
                '>' => break,
                '/' => {
                    self.expect('>')?;
                    self.closes_itself = true;
                    break;
                }
                space if is_space(space) => {
                    next = self.behind_space()?;
                    if is_name_start(next) {
                        self.at -= next.len_utf8();
                        self.attributes += 1;
                        if self.attributes > MAX_ATTRIBUTES {
                            return Err(XmlError::TooManyAttributes);
                        }
                        attributes.push(self.attribute()?);
                        next = self.some()?;
                    }
                }
                _ => return Err(XmlError::Invalid),
            }
        }
        if has_duplicate(&attributes) {
            return Err(XmlError::Invalid);
        }
        if !self.closes_itself {
            self.open.push(name);
        }
        Ok(Event::Start { name, attributes })
    }

    fn attribute(&mut self) -> Read<(&'a str, String)> {
        let (name, mut next) = self.name()?;
        if is_space(next) {
            next = self.behind_space()?;
        }
        if next != '=' {
            return Err(XmlError::Invalid);
        }
        let quote = self.behind_space()?;
        if !is_quote(quote) {
            return Err(XmlError::Invalid);
        }
        let mut value = String::new();
        loop {
            match self.some()? {
                char if char == quote => return Ok((name, value)),
                '&' => self.entity(&mut value)?,
                '\n' | '\t' => value.push(' '),
                '<' => return Err(XmlError::Invalid),
                char => value.push(char),
            }
        }
    }

    fn close_tag(&mut self) -> Read<Event<'a>> {
        let (name, mut next) = self.name()?;
        if is_space(next) {
            next = self.behind_space()?;
        }
        if next == '>' && self.open.pop() == Some(name) {
            Ok(Event::End)
        } else {
            Err(XmlError::Invalid)
        }
    }

    /// Two hyphens end a comment, so a third one behind them is an error.
    fn comment(&mut self) -> Read<()> {
        loop {
            if self.some()? == '-' && self.some()? == '-' {
                return self.expect('>');
            }
        }
    }

    fn character_data(&mut self) -> Read<Event<'a>> {
        if self.open.is_empty() {
            return Err(XmlError::Invalid);
        }
        let mut text = String::new();
        loop {
            text.push(self.some()?);
            if text.ends_with("]]>") {
                text.truncate(text.len() - "]]>".len());
                return Ok(Event::Text(text));
            }
        }
    }

    fn instruction(&mut self, declaration_possible: bool) -> Read<()> {
        let (target, next) = self.name()?;
        let named = target.starts_with(is_name_start);
        if !named || next != '?' && !is_space(next) {
            return Err(XmlError::Invalid);
        }
        if target == "xml" && declaration_possible {
            return self.declaration(next);
        }
        if target.eq_ignore_ascii_case("xml") {
            return Err(XmlError::Invalid);
        }
        let mut behind_question = next == '?';
        loop {
            let char = self.some()?;
            if char == '>' && behind_question {
                return Ok(());
            }
            behind_question = char == '?';
        }
    }

    fn declaration(&mut self, mut next: char) -> Read<()> {
        let mut expected: &[&str] = &["version"];
        while next != '?' {
            if !is_space(next) {
                return Err(XmlError::Invalid);
            }
            next = self.behind_space()?;
            if next == '?' {
                break;
            }
            let mut name = String::new();
            while next != '=' && !is_space(next) {
                name.push(next);
                next = self.some()?;
            }
            if is_space(next) {
                next = self.behind_space()?;
            }
            let quote = self.behind_space()?;
            if next != '=' || !is_quote(quote) || !expected.contains(&name.as_str()) {
                return Err(XmlError::Invalid);
            }
            let mut value = String::new();
            loop {
                match self.some()? {
                    char if char == quote => break,
                    '?' => return Err(XmlError::Invalid),
                    char => value.push(char),
                }
            }
            let valid = match name.as_str() {
                "version" => {
                    expected = &["encoding", "standalone"];
                    self.version_1_1 = value != "1.0";
                    value.strip_prefix("1.").is_some_and(|minor| {
                        !minor.is_empty() && minor.bytes().all(|byte| byte.is_ascii_digit())
                    })
                }
                "encoding" => {
                    expected = &["standalone"];
                    value.starts_with(|char: char| char.is_ascii_alphabetic())
                        && value
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
                }
                _ => {
                    expected = &[];
                    value == "yes" || value == "no"
                }
            };
            if !valid {
                return Err(XmlError::Invalid);
            }
            next = self.some()?;
        }
        if expected.contains(&"version") {
            return Err(XmlError::Invalid);
        }
        self.expect('>')
    }

    fn document_type(&mut self) -> Read<()> {
        if self.saw_document_type || self.saw_root {
            return Err(XmlError::Invalid);
        }
        self.saw_document_type = true;
        let mut in_subset = false;
        loop {
            match self.some()? {
                quote if is_quote(quote) => self.skip_to(quote)?,
                '>' if !in_subset => return Ok(()),
                '[' if !in_subset => in_subset = true,
                ']' if in_subset => in_subset = false,
                '<' if in_subset => self.subset_markup()?,
                _ => {}
            }
        }
    }

    fn subset_markup(&mut self) -> Read<()> {
        match self.some()? {
            '!' => {
                if self.some()? == '-' && self.some()? == '-' {
                    self.comment()?;
                }
                Ok(())
            }
            '?' => {
                self.skip_to('?')?;
                self.skip_to('>')
            }
            _ => Ok(()),
        }
    }

    fn skip_to(&mut self, end: char) -> Read<()> {
        while self.some()? != end {}
        Ok(())
    }
}

/// A code beyond every character is none.
fn parse_code(digits: &str, radix: u32) -> Option<u32> {
    let valid = !digits.is_empty() && digits.chars().all(|char| char.is_digit(radix));
    valid.then(|| u32::from_str_radix(digits, radix).ok())?
}

fn has_duplicate(attributes: &[(&str, String)]) -> bool {
    if attributes.len() <= 16 {
        let mut rest = attributes;
        while let Some(((name, _), others)) = rest.split_first() {
            if others.iter().any(|(other, _)| other == name) {
                return true;
            }
            rest = others;
        }
        return false;
    }
    let mut seen = HashSet::with_capacity(attributes.len());
    !attributes.iter().all(|(name, _)| seen.insert(*name))
}

fn is_quote(char: char) -> bool {
    char == '"' || char == '\''
}

/// A carriage return is a line feed by now.
fn is_space(char: char) -> bool {
    matches!(char, ' ' | '\t' | '\n')
}

fn is_name_start(char: char) -> bool {
    matches!(
        char,
        ':' | 'A'..='Z'
            | '_'
            | 'a'..='z'
            | '\u{c0}'..='\u{d6}'
            | '\u{d8}'..='\u{f6}'
            | '\u{f8}'..='\u{2ff}'
            | '\u{370}'..='\u{37d}'
            | '\u{37f}'..='\u{1fff}'
            | '\u{200c}'..='\u{200d}'
            | '\u{2070}'..='\u{218f}'
            | '\u{2c00}'..='\u{2fef}'
            | '\u{3001}'..='\u{d7ff}'
            | '\u{f900}'..='\u{fdcf}'
            | '\u{fdf0}'..='\u{fffd}'
            | '\u{10000}'..='\u{effff}'
    )
}

fn is_name_char(char: char) -> bool {
    is_name_start(char)
        || matches!(
            char,
            '-' | '.' | '0'..='9' | '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}'
        )
}

#[cfg(test)]
#[path = "xml_tests.rs"]
mod tests;
