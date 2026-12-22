#![allow(dead_code)]

//! Port of `apps/server/src/provider/Drivers/ClaudeSkills.ts` lines 1–332 (part 1 of 3).
//!
//! Shared types and the first part of the module: `ClaudeSkillScope`,
//! `ClaudeSkillRoot`, `FRONTMATTER_PATTERN`, `SkillFrontmatter`,
//! `parseFrontmatterBoolean`, `parseSkillFrontmatter` (incl. the `match`,
//! `frontmatter`, `parsed`, `repaired`, `scalar`, `record`, `name`,
//! `description` locals), the managed/settings path helpers
//! (`windowsEnvironmentValue`, `claudeManagedDirectory`,
//! `claudeManagedSettingsPaths`, `claudeSettingsPaths`), `findRepositoryRoot`,
//! `findPluginRepositoryRoot`, and `readSkillSettings`. Depends on the
//! `HostProcess` (#1944) and `claudeResetCredits` (#2055) ports; the remaining
//! declarations (lines 333–903) belong to parts 2 and 3.
//!
//! JS `Path.join` is separator-agnostic, so path building here uses
//! `PathBuf::push` (platform separator applied on join).

pub mod installed_plugins;
pub mod resolve_claude_config_dir_path;

#[cfg(test)]
mod discovery_tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// `ClaudeSkillScope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeSkillScope {
    User,
    Project,
}

/// `ClaudeSkillRoot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSkillRoot {
    pub directory: String,
    pub scope: ClaudeSkillScope,
    pub prefix: Option<String>,
}

/// `SkillFrontmatter`.
#[derive(Debug, Clone, PartialEq)]
pub enum SkillFrontmatter {
    Missing,
    Malformed,
    Parsed {
        name: Option<String>,
        description: Option<String>,
        user_invocation_only: bool,
        user_invocable: Option<bool>,
    },
}

/// `FRONTMATTER_PATTERN = /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/`.
fn frontmatter_block(contents: &str) -> Option<String> {
    let rest = strip_frontmatter_open(contents)?;
    // Non-greedy body up to the first "\n---" followed by "\n" or end of input.
    let mut search_from = 0usize;
    loop {
        let at = rest[search_from..].find("\n---")?;
        let at = search_from + at;
        let after_dashes = at + 4;
        let ends_at_line_end = rest.as_bytes().get(after_dashes).is_none()
            || rest.as_bytes()[after_dashes..].starts_with(b"\r\n")
            || rest.as_bytes()[after_dashes..].starts_with(b"\n");
        if ends_at_line_end {
            let body = &rest[..at];
            let body = body.strip_suffix('\r').unwrap_or(body);
            return Some(body.to_string());
        }
        search_from = after_dashes;
    }
}

fn strip_frontmatter_open(contents: &str) -> Option<&str> {
    let rest = contents.strip_prefix("---")?;
    if let Some(stripped) = rest.strip_prefix("\r\n") {
        Some(stripped)
    } else {
        rest.strip_prefix('\n')
    }
}

/// Claude accepts YAML 1.1 booleans that this YAML 1.2 parser leaves as strings or numbers.
pub fn parse_frontmatter_boolean(value: Option<&YamlValue>) -> Option<bool> {
    match value {
        Some(YamlValue::Bool(b)) => Some(*b),
        Some(YamlValue::Number(n)) => {
            if *n == 1.0 {
                Some(true)
            } else if *n == 0.0 {
                Some(false)
            } else {
                None
            }
        }
        Some(YamlValue::String(s)) => match s.trim().to_lowercase().as_str() {
            "true" | "yes" | "on" | "y" => Some(true),
            "false" | "no" | "off" | "n" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Minimal YAML document value for frontmatter parsing (`parseYamlDocument` subset).
#[derive(Debug, Clone, PartialEq)]
pub enum YamlValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Sequence(Vec<YamlValue>),
    Mapping(BTreeMap<String, YamlValue>),
}

pub fn parse_skill_frontmatter(contents: &str) -> SkillFrontmatter {
    let Some(frontmatter) = frontmatter_block(contents) else {
        return SkillFrontmatter::Missing;
    };
    let parsed = match parse_yaml_document_top(&frontmatter) {
        Ok(parsed) => parsed,
        Err(()) => {
            // Repair Claude's accepted ': ' scalars without disturbing comments or YAML structure.
            let repaired = repair_colon_scalars(&frontmatter);
            match parse_yaml_document_top(&repaired) {
                Ok(parsed) => parsed,
                Err(()) => return SkillFrontmatter::Malformed,
            }
        }
    };
    let YamlValue::Mapping(record) = &parsed else {
        return SkillFrontmatter::Malformed;
    };
    let name = match record.get("name") {
        Some(YamlValue::String(s)) => s.trim().to_string(),
        _ => String::new(),
    };
    let description = match record.get("description") {
        Some(YamlValue::String(s)) => s.trim().to_string(),
        _ => String::new(),
    };
    SkillFrontmatter::Parsed {
        name: if name.is_empty() { None } else { Some(name) },
        description: if description.is_empty() {
            None
        } else {
            Some(description)
        },
        user_invocation_only: parse_frontmatter_boolean(record.get("disable-model-invocation"))
            == Some(true),
        user_invocable: if parse_frontmatter_boolean(record.get("user-invocable")) == Some(false) {
            Some(false)
        } else {
            None
        },
    }
}

fn repair_colon_scalars(frontmatter: &str) -> String {
    frontmatter
        .lines()
        .map(|line| {
            let Some((prefix, value)) = split_key_prefix(line) else {
                return line.to_string();
            };
            let scalar_end = value.find(" #").unwrap_or(value.len());
            // " #" splitting also covers " \t" before '#'; mirror the TS split on /[ \t]+#/.
            let scalar_end = {
                let bytes = value.as_bytes();
                let mut cut = scalar_end;
                let mut i = 0;
                while i + 1 < bytes.len() {
                    if (bytes[i] == b' ' || bytes[i] == b'\t') && bytes[i + 1] == b'#' {
                        cut = i;
                        break;
                    }
                    i += 1;
                }
                cut
            };
            let scalar = &value[..scalar_end];
            if !contains_colon_space(scalar) || starts_with_flow_indicator(scalar) {
                return line.to_string();
            }
            format!("{prefix}{}{}", json_string(scalar), &value[scalar.len()..])
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn split_key_prefix(line: &str) -> Option<(String, &str)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
    {
        i += 1;
    }
    if i == 0 || i >= bytes.len() || bytes[i] != b':' {
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
        j += 1;
    }
    if j >= bytes.len() {
        return None;
    }
    Some((line[..j].to_string(), &line[j..]))
}

fn contains_colon_space(scalar: &str) -> bool {
    let bytes = scalar.as_bytes();
    bytes
        .windows(2)
        .any(|w| w[0] == b':' && (w[1] == b' ' || w[1] == b'\t'))
}

fn starts_with_flow_indicator(scalar: &str) -> bool {
    let first = scalar.chars().next().unwrap_or(' ');
    if "\"'[]{ }|>&*!#%@`".contains(first) {
        return true;
    }
    if matches!(first, '-' | '?' | ':') {
        let second = scalar.chars().nth(1);
        return second.is_none_or(|c| c == ' ' || c == '\t');
    }
    false
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// Parses a YAML document into the top-level value; `Err(())` on syntax errors
/// mirroring the JS `yaml` parser throwing.
fn parse_yaml_document_top(source: &str) -> Result<YamlValue, ()> {
    let mut parser = YamlParser::new(source);
    parser.parse_document()
}

struct YamlParser<'a> {
    lines: Vec<&'a str>,
    pos: usize,
}

impl<'a> YamlParser<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            lines: source.lines().collect(),
            pos: 0,
        }
    }

    fn parse_document(&mut self) -> Result<YamlValue, ()> {
        self.skip_blank_and_comments();
        if self.pos >= self.lines.len() {
            return Ok(YamlValue::Null);
        }
        let value = self.parse_block(0)?;
        Ok(value)
    }

    fn skip_blank_and_comments(&mut self) {
        while self.pos < self.lines.len() {
            let trimmed = self.lines[self.pos].trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_block(&mut self, min_indent: usize) -> Result<YamlValue, ()> {
        self.skip_blank_and_comments();
        let Some(line) = self.lines.get(self.pos) else {
            return Ok(YamlValue::Null);
        };
        let indent = leading_spaces(line);
        if indent < min_indent {
            return Ok(YamlValue::Null);
        }
        let content = &line[indent..];
        if is_sequence_entry(content) {
            return self.parse_sequence(indent);
        }
        if let Some((key, rest)) = split_yaml_key(content) {
            let _ = key;
            let _ = rest;
            return self.parse_mapping(indent);
        }
        let value = parse_yaml_scalar(content.trim())?;
        self.pos += 1;
        Ok(value)
    }

    fn parse_sequence(&mut self, indent: usize) -> Result<YamlValue, ()> {
        let mut items = Vec::new();
        while self.pos < self.lines.len() {
            let line = self.lines[self.pos];
            if line.trim().is_empty() || line.trim().starts_with('#') {
                self.pos += 1;
                continue;
            }
            if leading_spaces(line) != indent || !is_sequence_entry(&line[indent..]) {
                break;
            }
            let item_text = line[indent + 1..].trim();
            if item_text.is_empty() {
                self.pos += 1;
                items.push(self.parse_block(indent + 1)?);
            } else if split_yaml_key(item_text).is_some() {
                // `- key: value` opens a mapping whose keys align past the dash.
                let item_indent = indent + 2;
                self.lines[self.pos] = strip_prefix_spaces(line, item_indent);
                items.push(self.parse_mapping(item_indent)?);
            } else {
                items.push(parse_yaml_scalar(item_text)?);
                self.pos += 1;
            }
        }
        Ok(YamlValue::Sequence(items))
    }

    fn parse_mapping(&mut self, indent: usize) -> Result<YamlValue, ()> {
        let mut map = BTreeMap::new();
        while self.pos < self.lines.len() {
            let line = self.lines[self.pos];
            if line.trim().is_empty() || line.trim().starts_with('#') {
                self.pos += 1;
                continue;
            }
            if leading_spaces(line) != indent {
                break;
            }
            let content = &line[indent..];
            let Some((key, rest)) = split_yaml_key(content) else {
                break;
            };
            let rest = rest.trim();
            self.pos += 1;
            let value = if rest.is_empty() {
                self.parse_block(indent + 1)?
            } else if rest.starts_with('|') || rest.starts_with('>') {
                self.parse_block_scalar(indent)?
            } else {
                parse_yaml_scalar(strip_yaml_comment(rest).trim())?
            };
            map.insert(key, value);
        }
        Ok(YamlValue::Mapping(map))
    }

    fn parse_block_scalar(&mut self, parent_indent: usize) -> Result<YamlValue, ()> {
        let mut parts = Vec::new();
        while self.pos < self.lines.len() {
            let line = self.lines[self.pos];
            if line.trim().is_empty() {
                parts.push(String::new());
                self.pos += 1;
                continue;
            }
            if leading_spaces(line) <= parent_indent {
                break;
            }
            parts.push(line.trim().to_string());
            self.pos += 1;
        }
        while parts.last().is_some_and(|p| p.is_empty()) {
            parts.pop();
        }
        Ok(YamlValue::String(parts.join("\n")))
    }
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|b| *b == b' ').count()
}

fn is_sequence_entry(content: &str) -> bool {
    content == "-" || content.starts_with("- ") || content.starts_with("-\t")
}

fn strip_prefix_spaces(line: &str, count: usize) -> &str {
    let at = line
        .char_indices()
        .nth(count)
        .map(|(i, _)| i)
        .unwrap_or(line.len());
    &line[at..]
}

/// Splits `key: rest` where `:` is followed by space/end and key is unquoted
/// or single-quoted. Returns `(key, rest_after_colon)`.
fn split_yaml_key(content: &str) -> Option<(String, &str)> {
    if let Some(rest) = content.strip_prefix('\'') {
        let end = rest.find('\'')?;
        let key = &rest[..end];
        let after = &rest[end + 1..];
        let after = after.strip_prefix(':')?;
        if after.is_empty() || after.starts_with([' ', '\t']) {
            return Some((key.to_string(), after));
        }
        return None;
    }
    let bytes = content.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b':' => {
                let after = &content[i + 1..];
                if after.is_empty() || after.starts_with([' ', '\t']) {
                    let key = content[..i].trim().to_string();
                    if key.is_empty() {
                        return None;
                    }
                    return Some((key, after));
                }
                return None;
            }
            b'#' if i > 0 && (bytes[i - 1] == b' ' || bytes[i - 1] == b'\t') => return None,
            _ => i += 1,
        }
    }
    None
}

fn strip_yaml_comment(value: &str) -> &str {
    let bytes = value.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single
                && !in_double
                && i > 0
                && (bytes[i - 1] == b' ' || bytes[i - 1] == b'\t') =>
            {
                return &value[..i];
            }
            _ => {}
        }
        i += 1;
    }
    value
}

fn parse_yaml_scalar(text: &str) -> Result<YamlValue, ()> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == "~" || trimmed.eq_ignore_ascii_case("null") {
        return Ok(YamlValue::Null);
    }
    if trimmed.starts_with('[') {
        return parse_yaml_flow_sequence(trimmed);
    }
    if trimmed.starts_with('{') {
        return parse_yaml_flow_mapping(trimmed);
    }
    if trimmed.starts_with('"') {
        return parse_double_quoted(trimmed).map(YamlValue::String);
    }
    if trimmed.starts_with('\'') {
        return parse_single_quoted(trimmed).map(YamlValue::String);
    }
    match trimmed.to_lowercase().as_str() {
        "true" => return Ok(YamlValue::Bool(true)),
        "false" => return Ok(YamlValue::Bool(false)),
        _ => {}
    }
    if let Ok(n) = trimmed.parse::<f64>() {
        // YAML 1.2 numbers: plain integers/floats only (no leading-zero rules needed here).
        if trimmed
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit() || c == '-' || c == '+')
        {
            return Ok(YamlValue::Number(n));
        }
    }
    // A plain scalar containing ': ' is a YAML error (mapping values are not allowed here).
    if contains_colon_space(trimmed) {
        return Err(());
    }
    Ok(YamlValue::String(trimmed.to_string()))
}

fn parse_double_quoted(text: &str) -> Result<String, ()> {
    let mut out = String::new();
    let mut chars = text[1..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Ok(out),
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return Err(()),
            },
            other => out.push(other),
        }
    }
    Err(())
}

fn parse_single_quoted(text: &str) -> Result<String, ()> {
    let mut out = String::new();
    let mut chars = text[1..].chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                out.push('\'');
            } else {
                return Ok(out);
            }
        } else {
            out.push(c);
        }
    }
    Err(())
}

fn parse_yaml_flow_sequence(text: &str) -> Result<YamlValue, ()> {
    let inner = text.strip_prefix('[').ok_or(())?;
    let inner = inner.strip_suffix(']').ok_or(())?;
    let inner = inner.trim();
    if inner.is_empty() {
        return Ok(YamlValue::Sequence(Vec::new()));
    }
    let items = split_flow_items(inner)?;
    let mut values = Vec::new();
    for item in items {
        values.push(parse_yaml_scalar(item.trim())?);
    }
    Ok(YamlValue::Sequence(values))
}

fn parse_yaml_flow_mapping(text: &str) -> Result<YamlValue, ()> {
    let inner = text.strip_prefix('{').ok_or(())?;
    let inner = inner.strip_suffix('}').ok_or(())?;
    let inner = inner.trim();
    let mut map = BTreeMap::new();
    if inner.is_empty() {
        return Ok(YamlValue::Mapping(map));
    }
    for pair in split_flow_items(inner)? {
        let Some((key, value)) = pair.split_once(':') else {
            return Err(());
        };
        map.insert(
            key.trim().trim_matches(['"', '\'']).to_string(),
            parse_yaml_scalar(value.trim())?,
        );
    }
    Ok(YamlValue::Mapping(map))
}

fn split_flow_items(inner: &str) -> Result<Vec<String>, ()> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut depth = 0i32;
    for c in inner.chars() {
        match c {
            '\'' if !in_double => {
                in_single = !in_single;
                current.push(c);
            }
            '"' if !in_single => {
                in_double = !in_double;
                current.push(c);
            }
            '[' | '{' if !in_single && !in_double => {
                depth += 1;
                current.push(c);
            }
            ']' | '}' if !in_single && !in_double => {
                depth -= 1;
                if depth < 0 {
                    return Err(());
                }
                current.push(c);
            }
            ',' if !in_single && !in_double && depth == 0 => {
                items.push(current.clone());
                current.clear();
            }
            _ => current.push(c),
        }
    }
    if in_single || in_double || depth != 0 {
        return Err(());
    }
    if !current.trim().is_empty() || !items.is_empty() {
        items.push(current);
    }
    Ok(items)
}

/// A caller-supplied environment is a plain object, without Windows' case-insensitive keys.
pub fn windows_environment_value(
    environment: &HashMap<String, String>,
    name: &str,
) -> Option<String> {
    let key = name.to_lowercase();
    environment
        .iter()
        .find(|(candidate, _)| candidate.to_lowercase() == key)
        .map(|(_, value)| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// `platform: NodeJS.Platform` spellings used by the TS.
pub fn claude_managed_directory(
    platform: &str,
    environment: &HashMap<String, String>,
) -> Option<String> {
    if platform == "darwin" {
        return Some("/Library/Application Support/ClaudeCode".to_string());
    }
    if platform == "win32" {
        let program_files = windows_environment_value(environment, "ProgramFiles")?;
        return Some(join_path(&program_files, &["ClaudeCode"]));
    }
    Some("/etc/claude-code".to_string())
}

pub fn claude_managed_settings_paths(
    platform: &str,
    environment: &HashMap<String, String>,
) -> Vec<String> {
    let managed_directory = claude_managed_directory(platform, environment);
    let program_data = if platform == "win32" {
        windows_environment_value(environment, "ProgramData")
    } else {
        None
    };
    let mut paths = Vec::new();
    if let Some(program_data) = program_data {
        paths.push(join_path(
            &program_data,
            &["ClaudeCode", "managed-settings.json"],
        ));
    }
    if let Some(managed_directory) = managed_directory {
        paths.push(join_path(&managed_directory, &["managed-settings.json"]));
    }
    paths
}

/// Claude Code settings files, lowest precedence first.
pub fn claude_settings_paths(
    config_dir_path: &str,
    cwd: Option<&str>,
    platform: &str,
    environment: &HashMap<String, String>,
    repository_root: Option<&str>,
) -> Vec<String> {
    let root = repository_root.filter(|root| Some(*root) != cwd);
    let mut paths = vec![join_path(config_dir_path, &["settings.json"])];
    if let Some(cwd) = cwd {
        paths.push(join_path(cwd, &[".claude", "settings.json"]));
        paths.push(join_path(cwd, &[".claude", "settings.local.json"]));
    }
    if let Some(root) = root {
        paths.push(join_path(root, &[".claude", "settings.local.json"]));
    }
    paths.extend(claude_managed_settings_paths(platform, environment));
    paths
}

fn join_path(base: &str, parts: &[&str]) -> String {
    let mut path = PathBuf::from(base);
    for part in parts {
        path.push(part);
    }
    path.to_string_lossy().into_owned()
}

/// Walks up from `cwd` to the first directory containing `.git`.
pub fn find_repository_root(cwd: &str) -> Option<String> {
    let mut current = resolve_path(Path::new(cwd));
    loop {
        if current.join(".git").exists() {
            return Some(current.to_string_lossy().into_owned());
        }
        let parent = current.parent()?.to_path_buf();
        if parent == current {
            return None;
        }
        current = parent;
    }
}

/// Resolves a linked worktree's `.git` file back to the common repository root.
pub fn find_plugin_repository_root(cwd: &str) -> Option<String> {
    let root = find_repository_root(cwd)?;
    let root_path = PathBuf::from(&root);
    // A `.git` directory is not readable as a file, which makes `root` the answer.
    let git_file = std::fs::read_to_string(root_path.join(".git")).unwrap_or_default();
    if !js_trim(&git_file).starts_with("gitdir:") {
        return Some(root);
    }
    let git_directory =
        resolve_path(&root_path.join(js_trim(js_trim(&git_file).strip_prefix("gitdir:")?).trim()));
    let common_file = std::fs::read_to_string(git_directory.join("commondir")).unwrap_or_default();
    let worktree_file = std::fs::read_to_string(git_directory.join("gitdir")).unwrap_or_default();
    if js_trim(&common_file).is_empty() || js_trim(&worktree_file).is_empty() {
        return Some(root);
    }
    let common_directory = resolve_path(&git_directory.join(js_trim(&common_file)));
    let backlink_path =
        std::fs::canonicalize(resolve_path(&git_directory.join(js_trim(&worktree_file)))).ok();
    let worktree_git_path = std::fs::canonicalize(root_path.join(".git")).ok();
    if git_directory.parent() != Some(common_directory.join("worktrees").as_path())
        || backlink_path.is_none()
        || backlink_path != worktree_git_path
    {
        return Some(root);
    }
    // Claude shares plugin install records across linked worktrees, using their common repository.
    if common_directory
        .file_name()
        .is_some_and(|name| name == ".git")
    {
        common_directory
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned())
    } else {
        Some(common_directory.to_string_lossy().into_owned())
    }
}

fn resolve_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        normalize_components(path)
    } else {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        normalize_components(&base.join(path))
    }
}

fn normalize_components(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| {
        matches!(
            c,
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
    })
}

/// `SkillOverrideValue`: `"on" | "name-only" | "user-invocable-only" | "off"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillOverrideValue {
    On,
    NameOnly,
    UserInvocableOnly,
    Off,
}

impl SkillOverrideValue {
    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "on" => Some(Self::On),
            "name-only" => Some(Self::NameOnly),
            "user-invocable-only" => Some(Self::UserInvocableOnly),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// `SkillOverride`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillOverride {
    pub enabled: bool,
    pub user_invocation_only: bool,
}

pub fn parse_skill_override(value: SkillOverrideValue) -> SkillOverride {
    match value {
        SkillOverrideValue::Off => SkillOverride {
            enabled: false,
            user_invocation_only: false,
        },
        SkillOverrideValue::UserInvocableOnly => SkillOverride {
            enabled: true,
            user_invocation_only: true,
        },
        SkillOverrideValue::On | SkillOverrideValue::NameOnly => SkillOverride {
            enabled: true,
            user_invocation_only: false,
        },
    }
}

/// Lenient settings decode: comments/trailing commas tolerated, whole-file
/// validation (one invalid `skillOverrides` value drops the file's settings).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SkillSettings {
    pub skill_overrides: Option<BTreeMap<String, SkillOverrideValue>>,
    pub enabled_plugins: Option<BTreeMap<String, serde_json::Value>>,
    pub sync_claude_ai_plugins: Option<serde_json::Value>,
}

fn decode_skill_settings(contents: &str) -> Option<SkillSettings> {
    let value: serde_json::Value = serde_json::from_str(&strip_lenient_json(contents)).ok()?;
    let object = value.as_object()?;
    let mut settings = SkillSettings::default();
    if let Some(overrides) = object.get("skillOverrides") {
        let overrides = overrides.as_object()?;
        let mut parsed = BTreeMap::new();
        for (name, raw) in overrides {
            let value = raw.as_str()?;
            parsed.insert(name.clone(), SkillOverrideValue::from_str(value)?);
        }
        settings.skill_overrides = Some(parsed);
    }
    if let Some(plugins) = object.get("enabledPlugins") {
        settings.enabled_plugins = Some(
            plugins
                .as_object()?
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        );
    }
    settings.sync_claude_ai_plugins = object.get("syncClaudeAiPlugins").cloned();
    Some(settings)
}

fn strip_lenient_json(contents: &str) -> String {
    let mut out = String::with_capacity(contents.len());
    let bytes: Vec<char> = contents.chars().collect();
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_string {
            out.push(c);
            if c == '\\' && i + 1 < bytes.len() {
                out.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < bytes.len() && bytes[i + 1] == '/' {
            while i < bytes.len() && bytes[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < bytes.len() && bytes[i + 1] == '*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == '*' && bytes[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == ',' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_whitespace() {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == '}' || bytes[j] == ']') {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Result of `readSkillSettings`.
#[derive(Debug, Clone, Default)]
pub struct ReadSkillSettings {
    pub skill_overrides: BTreeMap<String, SkillOverride>,
    pub enabled_plugins: HashMap<String, bool>,
    pub managed_plugin_names: HashSet<String>,
    pub synced_plugins_hidden: bool,
}

pub fn read_skill_settings(
    config_dir_path: &str,
    cwd: Option<&str>,
    platform: &str,
    environment: &HashMap<String, String>,
) -> ReadSkillSettings {
    let mut overrides_by_name: BTreeMap<String, SkillOverride> = BTreeMap::new();
    let mut enabled_plugins: HashMap<String, bool> = HashMap::new();
    let mut managed_plugin_names: HashSet<String> = HashSet::new();
    let managed_paths: HashSet<String> = claude_managed_settings_paths(platform, environment)
        .into_iter()
        .collect();
    let mut synced_plugins_hidden = false;
    let repository_root = cwd.and_then(find_repository_root);
    let project_settings_path = cwd.map(|cwd| join_path(cwd, &[".claude", "settings.json"]));

    for settings_path in claude_settings_paths(
        config_dir_path,
        cwd,
        platform,
        environment,
        repository_root.as_deref(),
    ) {
        let Ok(contents) = std::fs::read_to_string(&settings_path) else {
            continue;
        };
        let Some(parsed) = decode_skill_settings(&contents) else {
            tracing::debug!(
                path = %settings_path,
                "claude settings file is unreadable; ignoring skill settings"
            );
            continue;
        };
        if let Some(overrides) = &parsed.skill_overrides {
            for (name, value) in overrides {
                overrides_by_name.insert(name.clone(), parse_skill_override(*value));
            }
        }
        if let Some(plugins) = &parsed.enabled_plugins {
            for (key, enabled) in plugins {
                if let Some(enabled) = enabled.as_bool() {
                    enabled_plugins.insert(key.clone(), enabled);
                    if managed_paths.contains(&settings_path) && key.contains('@') {
                        let name = key.split('@').next().unwrap_or(key);
                        managed_plugin_names.insert(plugin_name_key(name));
                    }
                } else {
                    // Extended formats replace lower-precedence values without enabling the plugin here.
                    enabled_plugins.remove(key);
                }
            }
        }
        // Claude ignores this switch in shared project settings, and honors only false.
        if parsed.sync_claude_ai_plugins.as_ref() == Some(&serde_json::Value::Bool(false))
            && Some(&settings_path) != project_settings_path.as_ref()
        {
            synced_plugins_hidden = true;
        }
    }

    ReadSkillSettings {
        skill_overrides: overrides_by_name,
        enabled_plugins,
        managed_plugin_names,
        synced_plugins_hidden,
    }
}

/// `pluginNameKey` (defined in part 2 of the TS file): normalizes a plugin
/// name for set membership.
pub fn plugin_name_key(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.nfc().collect::<String>().to_lowercase()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn plugin_name_key_ignores_case_and_how_accents_are_encoded() {
        assert_eq!(
            plugin_name_key("Tie\u{302}\u{301}ng"),
            plugin_name_key("ti\u{1ebf}ng")
        );
    }

    fn skill(name: &str, extra: &str) -> String {
        format!("---\nname: {name}\n{extra}---\n\n# Body")
    }

    // TS: "discovers user and project skills with frontmatter metadata" (frontmatter part)
    #[test]
    fn parses_basic_frontmatter() {
        let parsed = parse_skill_frontmatter(&skill(
            "codex-review",
            "description: Ask Codex for a review.\n",
        ));
        assert_eq!(
            parsed,
            SkillFrontmatter::Parsed {
                name: Some("codex-review".to_string()),
                description: Some("Ask Codex for a review.".to_string()),
                user_invocation_only: false,
                user_invocable: None,
            }
        );
        assert_eq!(
            parse_skill_frontmatter("# Just a heading\n"),
            SkillFrontmatter::Missing
        );
    }

    // TS: "recovers colon-bearing descriptions with invocation metadata intact"
    #[test]
    fn recovers_colon_bearing_descriptions() {
        for (description, comment) in [
            (
                "Browser automation + AI test authoring via kane-cli: run browser objectives, ...",
                "",
            ),
            (
                "Read C:\\skills\\guide#tag: continue with \"quoted\".",
                " # trailing: comment",
            ),
        ] {
            let contents = format!(
                "---\nname: frontmatter-alias\ndescription: {description}{comment}\nallowed-tools: [Read, Write]\ndisable-model-invocation: yes\nuser-invocable: no\n---"
            );
            assert_eq!(
                parse_skill_frontmatter(&contents),
                SkillFrontmatter::Parsed {
                    name: Some("frontmatter-alias".to_string()),
                    description: Some(description.to_string()),
                    user_invocation_only: true,
                    user_invocable: Some(false),
                },
                "description={description:?}"
            );
        }
    }

    // TS: "falls back to the directory name and skips malformed frontmatter" (frontmatter part)
    #[test]
    fn malformed_frontmatter_is_reported() {
        for field in [
            "name: [unclosed",
            "allowed-tools: [Read, Write",
            "name: \"unclosed: text",
        ] {
            let contents = format!("---\ndescription: Run: browser objectives.\n{field}\n---");
            assert_eq!(
                parse_skill_frontmatter(&contents),
                SkillFrontmatter::Malformed,
                "field={field:?}"
            );
        }
    }

    // TS: "accepts the YAML 1.1 boolean spellings Claude Code allows" (frontmatter part)
    #[test]
    fn accepts_yaml_11_boolean_spellings() {
        for (value, expected_only, expected_invocable) in [
            ("yes", true, None),
            ("no", false, Some(false)),
            ("off", false, Some(false)),
            ("true", true, None),
            ("false", false, Some(false)),
            ("on", true, None),
            ("y", true, None),
            ("n", false, Some(false)),
        ] {
            let parsed = parse_skill_frontmatter(&format!(
                "---\ndisable-model-invocation: {value}\nuser-invocable: {value}\n---"
            ));
            let SkillFrontmatter::Parsed {
                user_invocation_only,
                user_invocable,
                ..
            } = parsed
            else {
                panic!("expected parsed for {value}");
            };
            assert_eq!(user_invocation_only, expected_only, "value={value}");
            assert_eq!(user_invocable, expected_invocable, "value={value}");
        }
    }

    #[test]
    fn boolean_parser_covers_numbers_and_non_strings() {
        assert_eq!(
            parse_frontmatter_boolean(Some(&YamlValue::Bool(true))),
            Some(true)
        );
        assert_eq!(
            parse_frontmatter_boolean(Some(&YamlValue::Number(1.0))),
            Some(true)
        );
        assert_eq!(
            parse_frontmatter_boolean(Some(&YamlValue::Number(0.0))),
            Some(false)
        );
        assert_eq!(
            parse_frontmatter_boolean(Some(&YamlValue::Number(2.0))),
            None
        );
        assert_eq!(
            parse_frontmatter_boolean(Some(&YamlValue::String(" TRUE ".to_string()))),
            Some(true)
        );
        assert_eq!(parse_frontmatter_boolean(Some(&YamlValue::Null)), None);
        assert_eq!(parse_frontmatter_boolean(None), None);
    }

    #[test]
    fn managed_and_settings_paths_follow_platform_rules() {
        let env: HashMap<String, String> = [
            ("programfiles".to_string(), "C:\\Program Files".to_string()),
            ("ProgramData".to_string(), "C:\\ProgramData".to_string()),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            claude_managed_directory("darwin", &env).as_deref(),
            Some("/Library/Application Support/ClaudeCode")
        );
        assert_eq!(
            claude_managed_directory("win32", &env),
            // Joined with the host's separator, as `path.join` does.
            Some(join_path("C:\\Program Files", &["ClaudeCode"]))
        );
        assert_eq!(
            claude_managed_directory("linux", &env).as_deref(),
            Some("/etc/claude-code")
        );
        let paths = claude_settings_paths("/cfg", Some("/ws"), "win32", &env, Some("/ws"));
        assert_eq!(paths.len(), 5);
        assert!(paths[0].ends_with("settings.json"));
        assert!(paths.contains(&join_path("/ws", &[".claude", "settings.json"])));
        assert!(paths.contains(&join_path("/ws", &[".claude", "settings.local.json"])));
        let managed = claude_managed_settings_paths("win32", &env);
        assert_eq!(managed.len(), 2);
        assert!(managed[0].ends_with("managed-settings.json"));
    }

    #[test]
    fn find_repository_root_walks_up_to_git_marker() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path().join("repo");
        let nested = root.join("a").join("b");
        std::fs::create_dir_all(&nested).expect("mkdir");
        std::fs::create_dir(root.join(".git")).expect("git dir");
        assert_eq!(
            find_repository_root(&nested.to_string_lossy()),
            Some(root.to_string_lossy().into_owned())
        );
    }

    #[test]
    fn skill_override_values_map_like_claude() {
        assert_eq!(
            parse_skill_override(SkillOverrideValue::Off),
            SkillOverride {
                enabled: false,
                user_invocation_only: false
            }
        );
        assert_eq!(
            parse_skill_override(SkillOverrideValue::UserInvocableOnly),
            SkillOverride {
                enabled: true,
                user_invocation_only: true
            }
        );
        assert_eq!(
            parse_skill_override(SkillOverrideValue::On),
            SkillOverride {
                enabled: true,
                user_invocation_only: false
            }
        );
        assert_eq!(SkillOverrideValue::from_str("bogus"), None);
    }

    #[test]
    fn invalid_override_value_drops_the_whole_file() {
        let contents =
            r#"{"skillOverrides": {"a": "on", "b": "bogus"}, "enabledPlugins": {"p@x": true}}"#;
        assert_eq!(decode_skill_settings(contents), None);
        let valid = r#"{"skillOverrides": {"a": "off"}, "enabledPlugins": {"p@x": true}, "syncClaudeAiPlugins": false}"#;
        let decoded = decode_skill_settings(valid).expect("decoded");
        assert_eq!(
            decoded.skill_overrides.expect("overrides").get("a"),
            Some(&SkillOverrideValue::Off)
        );
        assert_eq!(
            decoded.sync_claude_ai_plugins,
            Some(serde_json::Value::Bool(false))
        );
    }
}
