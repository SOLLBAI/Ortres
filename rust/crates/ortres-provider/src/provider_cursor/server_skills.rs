#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/skills.ts`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use ortres_shared::js_text::{is_js_space, js_trim, locale_compare};
use serde_json::{Map, Value};

use crate::server_commands::ServerProviderSkill;

pub const FRONTMATTER_PATTERN: &str = r"^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)";
pub const SKILL_MENTION_PATTERN: &str = r"(^|\s)\p{Sc}(?![0-9][0-9_]*(?:[kKmMbBtT]|[eE][0-9]+)?(?:\s|$))(?=[a-zA-Z0-9:_-]*[a-zA-Z])([a-zA-Z0-9][a-zA-Z0-9:_-]*)(?=\s|$)";
pub const HAS_SKILL_MENTION_PATTERN: &str = SKILL_MENTION_PATTERN;
pub const SLASH_SKILL_PATTERN: &str = r"(?:^|\s)\/([a-zA-Z0-9][a-zA-Z0-9:_-]*)(?=\s|$)";
pub const MAX_SKILL_DEPTH: usize = 10;
pub const MAX_SKILL_BYTES: u64 = 1_000_000;
pub const MAX_SKILL_SCAN_ENTRIES: usize = 10_000;
pub const MAX_SKILL_SCAN_STATS: usize = 100_000;
pub const MAX_SKILL_SCAN_BYTES: u64 = 8_000_000;

/// `CursorSkillFrontmatter`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CursorSkillFrontmatter {
    pub description: Option<String>,
    pub display_name: Option<String>,
    pub user_invocation_only: Option<bool>,
    pub user_invocable: Option<bool>,
    pub cli_visible: bool,
}

/// `CursorSkillScanBudget`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorSkillScanBudget {
    pub remaining_entries: usize,
    pub remaining_stats: usize,
    pub remaining_bytes: u64,
    pub exhausted: bool,
    pub incomplete: bool,
}

impl Default for CursorSkillScanBudget {
    fn default() -> Self {
        Self {
            remaining_entries: MAX_SKILL_SCAN_ENTRIES,
            remaining_stats: MAX_SKILL_SCAN_STATS,
            remaining_bytes: MAX_SKILL_SCAN_BYTES,
            exhausted: false,
            incomplete: false,
        }
    }
}

/// `CursorSkillsProbeError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorSkillsProbeError {
    pub reason: &'static str,
    pub cwd: Option<String>,
}

impl CursorSkillsProbeError {
    pub fn message(&self) -> String {
        let location = match &self.cwd {
            Some(cwd) => format!(" for '{cwd}'"),
            None => String::new(),
        };
        format!(
            "Cursor skill discovery{location} was incomplete ({}).",
            self.reason
        )
    }
}

impl fmt::Display for CursorSkillsProbeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for CursorSkillsProbeError {}

/// `orUndefined`: a filesystem error other than `NotFound` marks the scan incomplete.
pub fn or_undefined<T>(
    result: Result<T, io::Error>,
    budget: Option<&mut CursorSkillScanBudget>,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            if error.kind() != io::ErrorKind::NotFound
                && let Some(budget) = budget
            {
                budget.incomplete = true;
            }
            None
        }
    }
}

/// `parseFrontmatterBoolean`.
pub fn parse_frontmatter_boolean(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => {
            if number.as_f64() == Some(1.0) {
                Some(true)
            } else if number.as_f64() == Some(0.0) {
                Some(false)
            } else {
                None
            }
        }
        Value::String(text) => match js_trim(text).to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" => Some(true),
            "false" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn match_frontmatter(contents: &str) -> Option<(&str, usize)> {
    let rest = contents.strip_prefix("---")?;
    let after_opening = if let Some(rest) = rest.strip_prefix("\r\n") {
        contents.len() - rest.len()
    } else {
        let rest = rest.strip_prefix('\n')?;
        contents.len() - rest.len()
    };
    let bytes = contents.as_bytes();
    let mut search = after_opening;
    while search < bytes.len() {
        let relative = contents[search..].find("\n---")?;
        let newline = search + relative;
        let (closing_start, after_dashes) =
            if newline > after_opening && bytes[newline - 1] == b'\r' {
                (newline - 1, newline + 4)
            } else {
                (newline, newline + 4)
            };
        let valid_tail = if after_dashes == bytes.len() {
            Some(after_dashes)
        } else if bytes[after_dashes] == b'\n' {
            Some(after_dashes + 1)
        } else if bytes[after_dashes] == b'\r' && bytes.get(after_dashes + 1) == Some(&b'\n') {
            Some(after_dashes + 2)
        } else {
            None
        };
        if let Some(match_end) = valid_tail {
            return Some((&contents[after_opening..closing_start], match_end));
        }
        search = newline + 1;
    }
    None
}

fn strip_yaml_comment(text: &str) -> &str {
    let bytes = text.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' if in_double => {
                index += 2;
                continue;
            }
            b'"' if !in_single => in_double = !in_double,
            b'\'' if !in_double => in_single = !in_single,
            b'#' if !in_single
                && !in_double
                && (index == 0 || bytes[index - 1].is_ascii_whitespace()) =>
            {
                return &text[..index];
            }
            _ => {}
        }
        index += 1;
    }
    text
}

fn parse_double_quoted(text: &str) -> Result<(String, &str), ()> {
    let mut output = String::new();
    let mut characters = text[1..].char_indices();
    let mut end = None;
    while let Some((offset, character)) = characters.next() {
        match character {
            '"' => {
                end = Some(1 + offset + 1);
                break;
            }
            '\\' => {
                let Some((_, escaped)) = characters.next() else {
                    return Err(());
                };
                output.push(match escaped {
                    '"' => '"',
                    '\\' => '\\',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    '0' => '\0',
                    other => other,
                });
            }
            other => output.push(other),
        }
    }
    let end = end.ok_or(())?;
    let rest = js_trim(strip_yaml_comment(&text[end..]));
    if !rest.is_empty() {
        return Err(());
    }
    Ok((output, &text[end..]))
}

fn parse_single_quoted(text: &str) -> Result<(String, &str), ()> {
    let mut output = String::new();
    let mut characters = text[1..].char_indices().peekable();
    let mut end = None;
    while let Some((offset, character)) = characters.next() {
        if character == '\'' {
            if let Some(&(_, '\'')) = characters.peek() {
                characters.next();
                output.push('\'');
                continue;
            }
            end = Some(1 + offset + 1);
            break;
        }
        output.push(character);
    }
    let end = end.ok_or(())?;
    let rest = js_trim(strip_yaml_comment(&text[end..]));
    if !rest.is_empty() {
        return Err(());
    }
    Ok((output, &text[end..]))
}

fn split_flow_items(inner: &str) -> Result<Vec<&str>, ()> {
    let mut items = Vec::new();
    let mut depth = 0i32;
    let mut in_single = false;
    let mut in_double = false;
    let mut start = 0usize;
    let bytes = inner.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_double {
            if byte == b'\\' {
                index += 2;
                continue;
            }
            if byte == b'"' {
                in_double = false;
            }
        } else if in_single {
            if byte == b'\'' {
                if bytes.get(index + 1) == Some(&b'\'') {
                    index += 2;
                    continue;
                }
                in_single = false;
            }
        } else {
            match byte {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'[' | b'{' => depth += 1,
                b']' | b'}' => {
                    depth -= 1;
                    if depth < 0 {
                        return Err(());
                    }
                }
                b',' if depth == 0 => {
                    items.push(inner[start..index].trim());
                    start = index + 1;
                }
                _ => {}
            }
        }
        index += 1;
    }
    if in_single || in_double || depth != 0 {
        return Err(());
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() {
        items.push(tail);
    }
    Ok(items)
}

fn parse_inline_value(text: &str) -> Result<Value, ()> {
    let text = strip_yaml_comment(text).trim_end();
    if text.is_empty() {
        return Ok(Value::Null);
    }
    if text.starts_with('"') {
        return Ok(Value::String(parse_double_quoted(text)?.0));
    }
    if text.starts_with('\'') {
        return Ok(Value::String(parse_single_quoted(text)?.0));
    }
    if text.starts_with('[') {
        if !text.ends_with(']') {
            return Err(());
        }
        let inner = &text[1..text.len() - 1];
        let mut values = Vec::new();
        for item in split_flow_items(inner)? {
            if !item.is_empty() {
                values.push(parse_inline_value(item)?);
            }
        }
        return Ok(Value::Array(values));
    }
    if text.starts_with('{') {
        if !text.ends_with('}') {
            return Err(());
        }
        let inner = &text[1..text.len() - 1];
        let mut object = Map::new();
        for item in split_flow_items(inner)? {
            if item.is_empty() {
                continue;
            }
            let colon = item.find(':').ok_or(())?;
            let key = js_trim(&item[..colon]);
            if key.is_empty() {
                return Err(());
            }
            object.insert(key.to_owned(), parse_inline_value(&item[colon + 1..])?);
        }
        return Ok(Value::Object(object));
    }
    let plain = js_trim(strip_yaml_comment(text));
    if plain.is_empty() || plain == "~" || plain.eq_ignore_ascii_case("null") {
        return Ok(Value::Null);
    }
    if plain.eq_ignore_ascii_case("true") {
        return Ok(Value::Bool(true));
    }
    if plain.eq_ignore_ascii_case("false") {
        return Ok(Value::Bool(false));
    }
    if let Ok(number) = plain.parse::<f64>()
        && plain.chars().all(|character| {
            character.is_ascii_digit() || matches!(character, '.' | '-' | '+' | 'e' | 'E')
        })
        && let Some(number) = serde_json::Number::from_f64(number)
    {
        return Ok(Value::Number(number));
    }
    Ok(Value::String(plain.to_owned()))
}

struct YamlLine<'a> {
    raw: &'a str,
    indent: usize,
    content: &'a str,
}

fn collect_yaml_lines(text: &str) -> Result<Vec<YamlLine<'_>>, ()> {
    let mut lines = Vec::new();
    for raw in text.lines() {
        let expanded = raw.strip_suffix('\r').unwrap_or(raw);
        let indent_text = expanded
            .chars()
            .take_while(|character| *character == ' ' || *character == '\t')
            .collect::<String>();
        if indent_text.contains('\t') {
            return Err(());
        }
        let indent = indent_text.len();
        let content = &expanded[indent..];
        let trimmed = js_trim(content);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        lines.push(YamlLine {
            raw: expanded,
            indent,
            content,
        });
    }
    Ok(lines)
}

struct YamlParser<'a> {
    lines: Vec<YamlLine<'a>>,
    index: usize,
}

impl<'a> YamlParser<'a> {
    fn parse_block(&mut self, indent: usize) -> Result<Value, ()> {
        let Some(line) = self.lines.get(self.index) else {
            return Ok(Value::Null);
        };
        if line.indent != indent {
            return Err(());
        }
        let is_sequence = line.content == "-" || line.content.starts_with("- ");
        if is_sequence {
            self.parse_sequence(indent)
        } else {
            self.parse_mapping(indent)
        }
    }

    fn parse_sequence(&mut self, indent: usize) -> Result<Value, ()> {
        let mut items = Vec::new();
        while let Some(line) = self.lines.get(self.index) {
            if line.indent < indent {
                break;
            }
            if line.indent != indent {
                return Err(());
            }
            if !(line.content == "-" || line.content.starts_with("- ")) {
                break;
            }
            let rest = line.content.strip_prefix('-').unwrap_or("").trim();
            if rest.is_empty() {
                return Err(());
            }
            items.push(parse_inline_value(rest)?);
            self.index += 1;
        }
        Ok(Value::Array(items))
    }

    fn parse_block_scalar(&mut self, indent: usize, rest: &str) -> Result<Value, ()> {
        let indicator = rest.split_whitespace().next().unwrap_or(rest);
        let folded = indicator.starts_with('>');
        let chomp_strip = indicator.contains('-');
        self.index += 1;
        let mut content: Vec<String> = Vec::new();
        let mut base_indent: Option<usize> = None;
        while let Some(line) = self.lines.get(self.index) {
            if line.indent <= indent {
                break;
            }
            let base = match base_indent {
                Some(base) => base,
                None => {
                    base_indent = Some(line.indent);
                    line.indent
                }
            };
            let cut = base.min(line.indent);
            let raw_line = line.raw;
            content.push(raw_line.get(cut..).unwrap_or("").to_owned());
            self.index += 1;
        }
        let value = if folded {
            let mut result = String::new();
            for line in &content {
                if !result.is_empty() && !result.ends_with('\n') {
                    result.push(' ');
                }
                result.push_str(line);
            }
            if !chomp_strip {
                result.push('\n');
            }
            result
        } else {
            let mut result = content.join("\n");
            if !chomp_strip {
                result.push('\n');
            }
            result
        };
        Ok(Value::String(value))
    }

    fn parse_mapping(&mut self, indent: usize) -> Result<Value, ()> {
        let mut object = Map::new();
        while let Some(line) = self.lines.get(self.index) {
            if line.indent < indent {
                break;
            }
            if line.indent != indent {
                return Err(());
            }
            if line.content == "-" || line.content.starts_with("- ") {
                break;
            }
            let colon = find_mapping_colon(line.content).ok_or(())?;
            let key = js_trim(&line.content[..colon]);
            if key.is_empty() {
                return Err(());
            }
            let rest = js_trim(&line.content[colon + 1..]);
            let value = if rest.is_empty() {
                self.index += 1;
                match self.lines.get(self.index) {
                    Some(next) if next.indent > indent => {
                        let child_indent = next.indent;
                        self.parse_block(child_indent)?
                    }
                    _ => Value::Null,
                }
            } else if rest.starts_with('|') || rest.starts_with('>') {
                self.parse_block_scalar(indent, rest)?
            } else {
                self.index += 1;
                parse_inline_value(rest)?
            };
            object.insert(key.to_owned(), value);
        }
        Ok(Value::Object(object))
    }
}

fn find_mapping_colon(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' if in_double => {
                index += 2;
                continue;
            }
            b'"' if !in_single => in_double = !in_double,
            b'\'' if !in_double => in_single = !in_single,
            b':' if !in_single && !in_double => {
                let next = bytes.get(index + 1);
                if next.is_none() || next.is_some_and(|byte| byte.is_ascii_whitespace()) {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

fn parse_yaml_document(text: &str) -> Result<Value, ()> {
    let lines = collect_yaml_lines(text)?;
    if lines.is_empty() {
        return Ok(Value::Null);
    }
    let first_indent = lines[0].indent;
    if first_indent != 0 {
        return Err(());
    }
    let mut parser = YamlParser { lines, index: 0 };
    let value = parser.parse_block(0)?;
    if parser.index != parser.lines.len() {
        return Err(());
    }
    Ok(value)
}

/// `parseSkillFrontmatter`.
pub fn parse_skill_frontmatter(contents: &str) -> Option<CursorSkillFrontmatter> {
    let Some((capture, _)) = match_frontmatter(contents) else {
        return Some(CursorSkillFrontmatter {
            description: None,
            display_name: None,
            user_invocation_only: None,
            user_invocable: None,
            cli_visible: true,
        });
    };
    let parsed = parse_yaml_document(capture).ok()?;
    if !parsed.is_object() && !parsed.is_array() {
        return None;
    }
    let empty = Map::new();
    let record = parsed.as_object().unwrap_or(&empty);
    let metadata = record.get("metadata").and_then(Value::as_object);
    let raw_surfaces = metadata.and_then(|metadata| metadata.get("surfaces"));
    let surfaces: Vec<String> = match raw_surfaces {
        Some(Value::Array(surfaces)) => surfaces
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Some(Value::String(surfaces)) => surfaces.split(',').map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    let cli_visible = surfaces.is_empty()
        || surfaces
            .iter()
            .any(|surface| js_trim(surface).eq_ignore_ascii_case("cli"));
    let description = record
        .get("description")
        .and_then(Value::as_str)
        .map(js_trim)
        .filter(|description| !description.is_empty())
        .map(str::to_owned);
    let display_name = record
        .get("name")
        .and_then(Value::as_str)
        .map(js_trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    let user_invocation_only = (parse_frontmatter_boolean(
        record
            .get("disable-model-invocation")
            .unwrap_or(&Value::Null),
    ) == Some(true))
    .then_some(true);
    let user_invocable =
        (parse_frontmatter_boolean(record.get("user-invocable").unwrap_or(&Value::Null))
            == Some(false))
        .then_some(false);
    Some(CursorSkillFrontmatter {
        description,
        display_name,
        user_invocation_only,
        user_invocable,
        cli_visible,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileKind {
    File,
    Directory,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileInfo {
    kind: FileKind,
    size: u64,
}

trait SkillFs {
    fn real_path(&self, path: &Path) -> io::Result<PathBuf>;
    fn read_directory(&self, path: &Path) -> io::Result<Vec<String>>;
    fn stat(&self, path: &Path) -> io::Result<FileInfo>;
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path
}

#[cfg(not(windows))]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

fn real_path(path: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(path).map(strip_verbatim_prefix)
}

fn fs_stat(path: &Path) -> io::Result<FileInfo> {
    let metadata = std::fs::metadata(path)?;
    let kind = if metadata.is_file() {
        FileKind::File
    } else if metadata.is_dir() {
        FileKind::Directory
    } else {
        FileKind::Other
    };
    Ok(FileInfo {
        kind,
        size: metadata.len(),
    })
}

fn fs_read_directory(path: &Path) -> io::Result<Vec<String>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        entries.push(entry.file_name().to_string_lossy().into_owned());
    }
    entries.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    Ok(entries)
}

struct RealSkillFs;

impl SkillFs for RealSkillFs {
    fn real_path(&self, path: &Path) -> io::Result<PathBuf> {
        real_path(path)
    }

    fn read_directory(&self, path: &Path) -> io::Result<Vec<String>> {
        fs_read_directory(path)
    }

    fn stat(&self, path: &Path) -> io::Result<FileInfo> {
        fs_stat(path)
    }
}

fn base_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn discover_skills_in_root_with<F: SkillFs>(
    fs: &F,
    directory: &Path,
    scope: &str,
    budget: &mut CursorSkillScanBudget,
    scanned_roots: &mut HashSet<String>,
) -> Vec<ServerProviderSkill> {
    let mut skills = Vec::new();
    if budget.exhausted {
        return skills;
    }
    let Some(root_directory) = or_undefined(fs.real_path(directory), Some(budget)) else {
        return skills;
    };
    let root_key = path_string(&root_directory);
    if !scanned_roots.insert(root_key) {
        return skills;
    }
    let mut visited_directories: HashSet<String> = HashSet::new();

    #[allow(clippy::too_many_arguments)]
    fn visit<F: SkillFs>(
        fs: &F,
        directory: &Path,
        depth: usize,
        scope: &str,
        root_directory: &Path,
        budget: &mut CursorSkillScanBudget,
        visited_directories: &mut HashSet<String>,
        skills: &mut Vec<ServerProviderSkill>,
    ) {
        if budget.exhausted {
            return;
        }
        let Some(resolved_directory) = or_undefined(fs.real_path(directory), Some(budget)) else {
            return;
        };
        let resolved_key = path_string(&resolved_directory);
        if !visited_directories.insert(resolved_key) {
            return;
        }
        let inside_root =
            resolved_directory == root_directory || resolved_directory.starts_with(root_directory);
        if budget.remaining_stats == 0 {
            budget.exhausted = true;
            return;
        }
        budget.remaining_stats -= 1;
        let skill_path = directory.join("SKILL.md");
        let skill_info = or_undefined(fs.stat(&skill_path), Some(budget));
        if let Some(info) = skill_info
            && info.kind == FileKind::File
        {
            let mut frontmatter: Option<CursorSkillFrontmatter> = Some(CursorSkillFrontmatter {
                description: None,
                display_name: None,
                user_invocation_only: None,
                user_invocable: None,
                cli_visible: true,
            });
            if info.size <= MAX_SKILL_BYTES && info.size <= budget.remaining_bytes {
                let contents = or_undefined(std::fs::read_to_string(&skill_path), None);
                if let Some(contents) = contents {
                    budget.remaining_bytes -= info.size;
                    frontmatter = parse_skill_frontmatter(&contents);
                }
            }
            let name = js_trim(&base_name(directory)).to_owned();
            if let Some(frontmatter) = frontmatter
                && frontmatter.cli_visible
                && !name.is_empty()
            {
                let display_name = frontmatter
                    .display_name
                    .filter(|display| !display.is_empty() && display != &name);
                skills.push(ServerProviderSkill {
                    name,
                    description: frontmatter.description,
                    path: path_string(&skill_path),
                    scope: Some(scope.to_owned()),
                    enabled: true,
                    display_name,
                    short_description: None,
                    user_invocation_only: frontmatter.user_invocation_only,
                    user_invocable: frontmatter.user_invocable,
                });
            }
        }
        if !inside_root {
            return;
        }
        let Some(entries) = or_undefined(fs.read_directory(directory), Some(budget)) else {
            return;
        };
        for entry in entries {
            if entry == "node_modules" {
                continue;
            }
            if budget.remaining_stats == 0 {
                budget.exhausted = true;
                return;
            }
            budget.remaining_stats -= 1;
            let child = directory.join(&entry);
            let Some(info) = or_undefined(fs.stat(&child), Some(budget)) else {
                continue;
            };
            if info.kind != FileKind::Directory {
                continue;
            }
            if depth >= MAX_SKILL_DEPTH {
                continue;
            }
            if budget.remaining_entries == 0 {
                budget.exhausted = true;
                return;
            }
            budget.remaining_entries -= 1;
            visit(
                fs,
                &child,
                depth + 1,
                scope,
                root_directory,
                budget,
                visited_directories,
                skills,
            );
        }
    }

    visit(
        fs,
        &root_directory,
        0,
        scope,
        &root_directory,
        budget,
        &mut visited_directories,
        &mut skills,
    );
    skills
}

/// `discoverSkillsInRoot`.
pub fn discover_skills_in_root(
    directory: &str,
    scope: &str,
    budget: &mut CursorSkillScanBudget,
    scanned_roots: &mut HashSet<String>,
) -> Vec<ServerProviderSkill> {
    discover_skills_in_root_with(
        &RealSkillFs,
        Path::new(directory),
        scope,
        budget,
        scanned_roots,
    )
}

fn env_value<'a>(environment: &'a [(String, Option<String>)], key: &str) -> Option<&'a str> {
    environment
        .iter()
        .find(|(name, _)| name == key)
        .and_then(|(_, value)| value.as_deref())
}

fn user_home(environment: &[(String, Option<String>)]) -> String {
    for key in ["HOME", "USERPROFILE"] {
        if let Some(value) = env_value(environment, key) {
            let trimmed = js_trim(value);
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    ortres_shared::host_process::home_directory()
}

fn roots_below(base: &str, scope: &str) -> Vec<(PathBuf, String)> {
    let base = Path::new(base);
    [".cursor", ".agents", ".codex", ".claude"]
        .iter()
        .map(|directory| (base.join(directory).join("skills"), scope.to_owned()))
        .collect()
}

/// `inspectCursorSkills`. Returns the sorted skills and the failure reason, if any.
pub fn inspect_cursor_skills(
    cwd: Option<&str>,
    environment: &[(String, Option<String>)],
) -> (Vec<ServerProviderSkill>, Option<&'static str>) {
    let home = user_home(environment);
    let mut roots: Vec<(PathBuf, String)> = Vec::new();
    if let Some(cwd) = cwd
        && !cwd.is_empty()
    {
        roots.extend(roots_below(cwd, "project"));
    }
    roots.extend(roots_below(&home, "user"));
    roots.push((
        Path::new(&home).join(".cursor").join("skills-cursor"),
        "system".to_owned(),
    ));
    let mut skills_by_name: HashMap<String, ServerProviderSkill> = HashMap::new();
    let mut budget = CursorSkillScanBudget::default();
    let mut scanned_roots: HashSet<String> = HashSet::new();
    for (directory, scope) in roots {
        if budget.exhausted {
            break;
        }
        let skills = discover_skills_in_root_with(
            &RealSkillFs,
            &directory,
            &scope,
            &mut budget,
            &mut scanned_roots,
        );
        for skill in skills {
            skills_by_name.entry(skill.name.clone()).or_insert(skill);
        }
    }
    let mut skills: Vec<ServerProviderSkill> = skills_by_name.into_values().collect();
    skills.sort_by(|left, right| locale_compare(&left.name, &right.name));
    let failure_reason = if budget.exhausted {
        Some("scan-budget-exhausted")
    } else if budget.incomplete {
        Some("filesystem-error")
    } else {
        None
    };
    (skills, failure_reason)
}

/// `discoverCursorSkills`.
pub fn discover_cursor_skills(
    cwd: Option<&str>,
    environment: &[(String, Option<String>)],
) -> Vec<ServerProviderSkill> {
    inspect_cursor_skills(cwd, environment).0
}

/// `probeCursorSkills`.
pub fn probe_cursor_skills(
    cwd: Option<&str>,
    environment: &[(String, Option<String>)],
) -> Result<Vec<ServerProviderSkill>, CursorSkillsProbeError> {
    let (skills, failure_reason) = inspect_cursor_skills(cwd, environment);
    if let Some(reason) = failure_reason {
        return Err(CursorSkillsProbeError {
            reason,
            cwd: cwd.filter(|cwd| !cwd.is_empty()).map(str::to_owned),
        });
    }
    Ok(skills)
}

fn is_currency_symbol(character: char) -> bool {
    if character.is_ascii() {
        return character == '$';
    }
    unicode_general_category::get_general_category(character)
        == unicode_general_category::GeneralCategory::CurrencySymbol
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

/// Ranges of `$name` mentions as `(dollar_byte, end_byte, name)`.
pub(crate) fn skill_mentions(prompt: &str) -> Vec<(usize, usize, String)> {
    let characters: Vec<(usize, char)> = prompt.char_indices().collect();
    let chars: Vec<char> = characters.iter().map(|(_, character)| *character).collect();
    let mut matches = Vec::new();
    let mut index = 0usize;
    while index < characters.len() {
        let preceded_by_boundary = index == 0 || is_js_space(characters[index - 1].1);
        let (_, character) = characters[index];
        if !preceded_by_boundary || !is_currency_symbol(character) {
            index += 1;
            continue;
        }
        let name_start = index + 1;
        if is_money_amount(&chars, name_start) {
            index += 1;
            continue;
        }
        let Some(&(_, first)) = characters.get(name_start) else {
            index += 1;
            continue;
        };
        if !first.is_ascii_alphanumeric() {
            index += 1;
            continue;
        }
        let mut name_end = name_start;
        let mut has_letter = false;
        while let Some(&(_, next)) = characters.get(name_end) {
            if !is_name_character(next) {
                break;
            }
            has_letter |= next.is_ascii_alphabetic();
            name_end += 1;
        }
        let ends_at_boundary = name_end == characters.len()
            || characters
                .get(name_end)
                .is_some_and(|(_, next)| is_js_space(*next));
        if !has_letter || !ends_at_boundary {
            index += 1;
            continue;
        }
        let name: String = characters[name_start..name_end]
            .iter()
            .map(|(_, character)| *character)
            .collect();
        matches.push((
            characters[index].0,
            if name_end < characters.len() {
                characters[name_end].0
            } else {
                prompt.len()
            },
            name,
        ));
        index = name_end;
    }
    matches
}

/// `hasCursorSkillMention`.
pub fn has_cursor_skill_mention(prompt: &str) -> bool {
    !skill_mentions(prompt).is_empty()
}

/// `rewriteCursorSkillMentions`.
pub fn rewrite_cursor_skill_mentions(prompt: &str, skill_names: &HashSet<String>) -> String {
    let mut output = String::with_capacity(prompt.len());
    let mut cursor = 0usize;
    for (dollar, end, name) in skill_mentions(prompt) {
        output.push_str(&prompt[cursor..dollar]);
        if skill_names.contains(&name) {
            output.push('/');
            output.push_str(&name);
        } else {
            output.push_str(&prompt[dollar..end]);
        }
        cursor = end;
    }
    output.push_str(&prompt[cursor..]);
    output
}

/// `cursorSlashSkillNames`.
pub fn cursor_slash_skill_names(prompt: &str) -> HashSet<String> {
    let characters: Vec<(usize, char)> = prompt.char_indices().collect();
    let mut names = HashSet::new();
    let mut index = 0usize;
    while index < characters.len() {
        let (_, character) = characters[index];
        let preceded_by_boundary = index == 0 || is_js_space(characters[index - 1].1);
        if character != '/' || !preceded_by_boundary {
            index += 1;
            continue;
        }
        let Some(&(_, first)) = characters.get(index + 1) else {
            index += 1;
            continue;
        };
        if !first.is_ascii_alphanumeric() {
            index += 1;
            continue;
        }
        let mut end = index + 2;
        while let Some(&(_, next)) = characters.get(end) {
            if !is_name_character(next) {
                break;
            }
            end += 1;
        }
        let ends_at_boundary = end == characters.len()
            || characters
                .get(end)
                .is_some_and(|(_, next)| is_js_space(*next));
        if ends_at_boundary {
            let name: String = characters[index + 1..end]
                .iter()
                .map(|(_, character)| *character)
                .collect();
            names.insert(name);
            index = end;
        } else {
            index += 1;
        }
    }
    names
}

fn without_frontmatter(contents: &str) -> &str {
    match match_frontmatter(contents) {
        Some((_, end)) => &contents[end..],
        None => contents,
    }
}

/// `appendCursorInvokedSkills`.
pub fn append_cursor_invoked_skills(prompt: &str, skills: &[(String, String)]) -> String {
    if skills.is_empty() {
        return prompt.to_owned();
    }
    let blocks: Vec<String> = skills
        .iter()
        .map(|(name, contents)| {
            format!(
                "<skill name=\"{name}\">\n{}\n</skill>",
                js_trim(without_frontmatter(contents))
            )
        })
        .collect();
    format!(
        "{prompt}\n\nThe user invoked these skills. Follow their instructions:\n\n{}",
        blocks.join("\n\n")
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    fn canonical(path: &Path) -> String {
        path_string(&real_path(path).expect("real path"))
    }

    fn write_skill_dir(directory: &Path, contents: &str) {
        std::fs::create_dir_all(directory).expect("mkdir");
        std::fs::write(directory.join("SKILL.md"), contents).expect("write");
    }

    fn write_skill(root: &Path, name: &str, contents: &str) {
        write_skill_dir(&root.join(name), contents);
    }

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), Some((*value).to_owned())))
            .collect()
    }

    fn names(skills: &[ServerProviderSkill]) -> Vec<&str> {
        skills.iter().map(|skill| skill.name.as_str()).collect()
    }

    #[test]
    fn discovers_project_user_then_builtin_skills_by_precedence() {
        let home = TempDir::new().expect("home");
        let workspace = TempDir::new().expect("workspace");
        let home_path = home.path();
        let workspace_path = workspace.path();
        let home_root = canonical(home_path);
        let workspace_root = canonical(workspace_path);
        write_skill(
            &Path::new(&home_root).join(".cursor").join("skills"),
            "review",
            "---\ndescription: user review\n---\n",
        );
        write_skill(
            &Path::new(&workspace_root)
                .join(".agents")
                .join("skills")
                .join("nested"),
            "review",
            "---\nname: Review changes\ndescription: project review\n---\n",
        );
        write_skill(
            &Path::new(&workspace_root).join(".cursor").join("skills"),
            "internal",
            "---\nuser-invocable: false\n---\n",
        );
        write_skill(
            &Path::new(&workspace_root).join(".cursor").join("skills"),
            "oversized",
            &"x".repeat(1_000_001),
        );
        let builtin_root = Path::new(&home_root).join(".cursor").join("skills-cursor");
        write_skill(
            &builtin_root,
            "loop",
            "---\ndescription: builtin loop\n---\n",
        );
        write_skill(
            &builtin_root,
            "review",
            "---\ndescription: builtin review\n---\n",
        );
        write_skill(
            &builtin_root,
            "ide-only",
            "---\nmetadata:\n  surfaces:\n    - ide\n---\n",
        );
        std::fs::create_dir_all(Path::new(&home_root).join(".codex")).expect("codex");
        std::fs::write(
            Path::new(&home_root).join(".codex").join("skills"),
            "not a directory",
        )
        .expect("write");

        let environment = env(&[("HOME", &home_root)]);
        let skills = discover_cursor_skills(Some(&workspace_root), &environment);
        assert_eq!(
            names(&skills),
            vec!["internal", "loop", "oversized", "review"]
        );
        assert_eq!(
            skills[0],
            ServerProviderSkill {
                name: "internal".to_owned(),
                description: None,
                path: path_string(
                    &Path::new(&workspace_root)
                        .join(".cursor")
                        .join("skills")
                        .join("internal")
                        .join("SKILL.md")
                ),
                scope: Some("project".to_owned()),
                enabled: true,
                display_name: None,
                short_description: None,
                user_invocation_only: None,
                user_invocable: Some(false),
            }
        );
        assert_eq!(
            skills[1],
            ServerProviderSkill {
                name: "loop".to_owned(),
                description: Some("builtin loop".to_owned()),
                path: path_string(&builtin_root.join("loop").join("SKILL.md")),
                scope: Some("system".to_owned()),
                enabled: true,
                display_name: None,
                short_description: None,
                user_invocation_only: None,
                user_invocable: None,
            }
        );
        assert_eq!(skills[2].name, "oversized");
        assert_eq!(skills[2].description, None);
        assert_eq!(
            skills[3],
            ServerProviderSkill {
                name: "review".to_owned(),
                description: Some("project review".to_owned()),
                path: path_string(
                    &Path::new(&workspace_root)
                        .join(".agents")
                        .join("skills")
                        .join("nested")
                        .join("review")
                        .join("SKILL.md")
                ),
                scope: Some("project".to_owned()),
                enabled: true,
                display_name: Some("Review changes".to_owned()),
                short_description: None,
                user_invocation_only: None,
                user_invocable: None,
            }
        );
        assert!(probe_cursor_skills(Some(&workspace_root), &environment).is_err());
    }

    #[test]
    fn skips_a_skill_tree_deeper_than_the_limit_instead_of_failing_discovery() {
        let home = TempDir::new().expect("home");
        let workspace = TempDir::new().expect("workspace");
        let home_root = canonical(home.path());
        let workspace_root = canonical(workspace.path());
        write_skill(
            &Path::new(&workspace_root).join(".agents").join("skills"),
            "review",
            "---\n---\n",
        );
        let user_root = Path::new(&home_root).join(".claude").join("skills");
        let at_limit = user_root
            .join("deep")
            .join("2")
            .join("3")
            .join("4")
            .join("5")
            .join("6")
            .join("7")
            .join("8")
            .join("9")
            .join("deep-skill");
        write_skill_dir(&at_limit, "---\n---\n");
        write_skill_dir(&at_limit.join("below"), "---\n---\n");
        write_skill_dir(&user_root.join("later"), "---\n---\n");
        let environment = env(&[("HOME", &home_root)]);
        let expected_names = vec!["deep-skill", "later", "review"];
        let discovered = discover_cursor_skills(Some(&workspace_root), &environment);
        assert_eq!(names(&discovered), expected_names);
        assert_eq!(discovered[0].path, path_string(&at_limit.join("SKILL.md")));
        assert_eq!(discovered[0].scope.as_deref(), Some("user"));
        assert_eq!(
            discovered[2].path,
            path_string(
                &Path::new(&workspace_root)
                    .join(".agents")
                    .join("skills")
                    .join("review")
                    .join("SKILL.md")
            )
        );
        let probed = probe_cursor_skills(Some(&workspace_root), &environment).expect("probe");
        assert_eq!(names(&probed), expected_names);
    }

    #[test]
    fn finds_sibling_skills_when_one_skill_ships_more_files_than_the_scan_budget() {
        let home = TempDir::new().expect("home");
        let workspace = TempDir::new().expect("workspace");
        let home_root = canonical(home.path());
        let workspace_root = canonical(workspace.path());
        let root = Path::new(&workspace_root).join(".cursor").join("skills");
        let artifacts = root.join("a-large").join("artifacts");
        std::fs::create_dir_all(&artifacts).expect("artifacts");
        std::fs::write(root.join("a-large").join("SKILL.md"), "---\n---\n").expect("skill");
        std::fs::create_dir_all(root.join("b-small")).expect("b-small");
        std::fs::write(root.join("b-small").join("SKILL.md"), "---\n---\n").expect("skill");
        for index in 0..11_000 {
            std::fs::write(artifacts.join(format!("file-{index}.txt")), "").expect("file");
        }
        let environment = env(&[("HOME", &home_root)]);
        let expected = vec!["a-large", "b-small"];
        let discovered = discover_cursor_skills(Some(&workspace_root), &environment);
        assert_eq!(names(&discovered), expected);
        let probed = probe_cursor_skills(Some(&workspace_root), &environment).expect("probe");
        assert_eq!(names(&probed), expected);
    }

    struct NoopFs {
        stats: AtomicUsize,
    }

    impl SkillFs for NoopFs {
        fn real_path(&self, path: &Path) -> io::Result<PathBuf> {
            Ok(path.to_path_buf())
        }

        fn read_directory(&self, path: &Path) -> io::Result<Vec<String>> {
            if path == Path::new("/workspace/.cursor/skills") {
                Ok((0..200_000).map(|index| format!("file-{index}")).collect())
            } else {
                Ok(Vec::new())
            }
        }

        fn stat(&self, path: &Path) -> io::Result<FileInfo> {
            self.stats.fetch_add(1, Ordering::SeqCst);
            if path == Path::new("/workspace/.cursor/skills") {
                return Ok(FileInfo {
                    kind: FileKind::Directory,
                    size: 0,
                });
            }
            if path_string(path).starts_with("/workspace/.cursor/skills/file-") {
                return Ok(FileInfo {
                    kind: FileKind::File,
                    size: 0,
                });
            }
            Err(io::Error::new(io::ErrorKind::NotFound, "missing"))
        }
    }

    #[test]
    fn stops_a_scan_of_a_huge_file_tree_instead_of_statting_every_file() {
        let fs = NoopFs {
            stats: AtomicUsize::new(0),
        };
        let mut budget = CursorSkillScanBudget::default();
        let mut scanned_roots = HashSet::new();
        let mut incomplete = false;
        let skills = discover_skills_in_root_with(
            &fs,
            Path::new("/workspace/.cursor/skills"),
            "project",
            &mut budget,
            &mut scanned_roots,
        );
        if budget.incomplete {
            incomplete = true;
        }
        assert!(skills.is_empty());
        assert!(budget.exhausted);
        assert!(!incomplete);
        let stats = fs.stats.load(Ordering::SeqCst);
        assert!(stats >= 100_000);
        assert!(stats <= 100_000);
    }

    #[cfg(unix)]
    fn create_dir_symlink(target: &Path, link: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[cfg(windows)]
    fn create_dir_symlink(target: &Path, link: &Path) -> io::Result<()> {
        std::os::windows::fs::symlink_dir(target, link)
    }

    #[test]
    fn treats_a_symlinked_skill_outside_the_root_as_a_package_boundary() {
        let home = TempDir::new().expect("home");
        let workspace = TempDir::new().expect("workspace");
        let library = TempDir::new().expect("library");
        let home_root = canonical(home.path());
        let workspace_root = canonical(workspace.path());
        let library_root = canonical(library.path());
        let library_path = Path::new(&library_root);
        write_skill(
            library_path,
            "shared-review",
            "---\ndescription: shared\n---\n",
        );
        write_skill(&library_path.join("shared-review"), "hidden", "---\n---\n");
        let root = Path::new(&workspace_root).join(".cursor").join("skills");
        std::fs::create_dir_all(&root).expect("root");
        let link = root.join("review");
        if create_dir_symlink(&library_path.join("shared-review"), &link).is_err() {
            return;
        }
        let environment = env(&[("HOME", &home_root)]);
        let skills = discover_cursor_skills(Some(&workspace_root), &environment);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "review");
        assert_eq!(skills[0].description.as_deref(), Some("shared"));
        assert_eq!(skills[0].path, path_string(&link.join("SKILL.md")));
        assert_eq!(skills[0].scope.as_deref(), Some("project"));
        assert!(probe_cursor_skills(Some(&workspace_root), &environment).is_ok());
    }

    #[test]
    fn rewrites_only_discovered_skill_mentions_into_cursor_slash_invocations() {
        assert!(has_cursor_skill_mention("use $Review_Pr:V2 here"));
        assert!(has_cursor_skill_mention("please $review this"));
        let names: HashSet<String> = ["review".to_owned()].into_iter().collect();
        assert_eq!(
            rewrite_cursor_skill_mentions("use $review, keep $HOME and 5$review", &names),
            "use $review, keep $HOME and 5$review"
        );
        assert_eq!(
            rewrite_cursor_skill_mentions("please $review this", &names),
            "please /review this"
        );
    }

    #[test]
    fn detects_and_invokes_digit_leading_cursor_skills_without_rewriting_money() {
        let names: HashSet<String> = ["2spec", "20k", "100M", "1e6"]
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        assert!(has_cursor_skill_mention("use $2spec here"));
        assert_eq!(
            rewrite_cursor_skill_mentions("use $2spec here", &names),
            "use /2spec here"
        );
        assert_eq!(
            rewrite_cursor_skill_mentions("use $2spec here", &HashSet::new()),
            "use $2spec here"
        );
        for text in [
            "pay $20 tomorrow",
            "budget $20k here",
            "cost $100M total",
            "limit $1e6 here",
        ] {
            assert!(!has_cursor_skill_mention(text), "text={text}");
            assert_eq!(rewrite_cursor_skill_mentions(text, &names), text);
        }
    }

    #[test]
    fn frontmatter_and_mention_helpers_match_typescript() {
        assert_eq!(parse_frontmatter_boolean(&json!(" yes ")), Some(true));
        assert_eq!(parse_frontmatter_boolean(&json!(0)), Some(false));
        assert_eq!(parse_frontmatter_boolean(&json!(2)), None);
        assert_eq!(parse_skill_frontmatter("---\nname: [unclosed\n---\n"), None);
        let metadata = parse_skill_frontmatter(
            "---\ndescription: ' hi '\ndisable-model-invocation: true\nmetadata:\n  surfaces: CLI, ide\n---\n",
        )
        .expect("frontmatter");
        assert_eq!(metadata.description.as_deref(), Some("hi"));
        assert_eq!(metadata.user_invocation_only, Some(true));
        assert!(metadata.cli_visible);
        let hidden = parse_skill_frontmatter("---\nmetadata:\n  surfaces:\n    - ide\n---\n")
            .expect("frontmatter");
        assert!(!hidden.cli_visible);
        let slash = cursor_slash_skill_names("/review and /a:b then /bad,");
        assert!(slash.contains("review"));
        assert!(slash.contains("a:b"));
        assert!(!slash.contains("bad"));
        assert_eq!(
            append_cursor_invoked_skills(
                "prompt",
                &[(
                    "review".to_owned(),
                    "---\ndescription: x\n---\n\nDo the review.\n".to_owned()
                )]
            ),
            "prompt\n\nThe user invoked these skills. Follow their instructions:\n\n<skill name=\"review\">\nDo the review.\n</skill>"
        );
        assert_eq!(append_cursor_invoked_skills("prompt", &[]), "prompt");
    }
}
