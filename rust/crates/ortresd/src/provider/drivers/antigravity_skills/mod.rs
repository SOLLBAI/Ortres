#![allow(dead_code)]

//! `apps/server/src/provider/Drivers/AntigravitySkills.ts`: discover Antigravity skills from the
//! native config/CLI roots, skills.json manifests and the instance's Antigravity profile plugins.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

/// Match Python `os.path.expanduser`: USERPROFILE, then HOMEDRIVE+HOMEPATH on Windows; HOME
/// elsewhere.
pub fn resolve_antigravity_user_home(
    platform: &str,
    environment: &HashMap<String, String>,
    home: &str,
) -> String {
    let env_value = |key: &str| {
        environment
            .get(key)
            .filter(|value| !value.is_empty())
            .map(String::as_str)
    };
    if platform == "win32" {
        if let Some(profile) = env_value("USERPROFILE") {
            return profile.to_owned();
        }
        if let (Some(drive), Some(path)) = (env_value("HOMEDRIVE"), env_value("HOMEPATH")) {
            return format!("{drive}{path}");
        }
        return home.to_owned();
    }
    match env_value("HOME") {
        Some(home_dir) => home_dir.to_owned(),
        None => home.to_owned(),
    }
}

/// Link private GEMINI_HOME skills to ~/.gemini; ~/.agents/skills is ignored because .agents/skills
/// is project-only.
pub fn antigravity_user_skill_directories(gemini_home: &str) -> [String; 2] {
    let base = Path::new(gemini_home);
    [
        base.join("config")
            .join("skills")
            .to_string_lossy()
            .into_owned(),
        base.join("antigravity-cli")
            .join("skills")
            .to_string_lossy()
            .into_owned(),
    ]
}

const MAX_SKILL_BYTES: i64 = 1_000_000;
const MAX_SCAN_BYTES: i64 = 8_000_000;
const MAX_SCAN_ENTRIES: i64 = 10_000;
const MAX_INHERIT_DEPTH: usize = 10;
// Typical frontmatter fits in one chunk, so most skills cost about this much of the scan budget.
const SKILL_READ_CHUNK_BYTES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFrontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillConfigEntry {
    pub path: String,
    pub include_only: Option<Vec<String>>,
    pub exclude: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SkillsConfig {
    pub inherits: Vec<SkillConfigEntry>,
    pub entries: Vec<SkillConfigEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct PluginPreferences {
    pub plugins: Option<HashMap<String, Option<bool>>>,
}

/// One of `"scan-budget-exhausted"` or `"filesystem-error"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravitySkillsProbeError {
    pub reason: &'static str,
    pub path: String,
    pub cause: Option<String>,
}

impl std::fmt::Display for AntigravitySkillsProbeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.reason == "scan-budget-exhausted" {
            write!(
                formatter,
                "Antigravity skill discovery exceeded its scan limit at '{}'.",
                self.path
            )
        } else {
            write!(
                formatter,
                "Antigravity could not read skills at '{}'.",
                self.path
            )
        }
    }
}

impl std::error::Error for AntigravitySkillsProbeError {}

fn probe_error(
    reason: &'static str,
    path: impl Into<String>,
    cause: Option<String>,
) -> AntigravitySkillsProbeError {
    AntigravitySkillsProbeError {
        reason,
        path: path.into(),
        cause,
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ScanBudget {
    remaining_bytes: i64,
    remaining_entries: i64,
}

/// A symlink loop resolves nowhere, like a dangling link.
fn is_symlink_loop(error: &std::io::Error) -> bool {
    error.kind() == ErrorKind::FilesystemLoop
        || matches!(error.raw_os_error(), Some(40) | Some(62))
        || (cfg!(windows) && error.raw_os_error() == Some(1921))
}

fn read_if_present<T>(
    result: std::io::Result<T>,
    path: &str,
) -> Result<Option<T>, AntigravitySkillsProbeError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) if is_symlink_loop(&error) => {
            tracing::warn!(path, %error, "skipping an Antigravity skills path in a symlink loop");
            Ok(None)
        }
        Err(error) => Err(probe_error(
            "filesystem-error",
            path,
            Some(error.to_string()),
        )),
    }
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| {
        matches!(
            c,
            '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
        )
    })
}

enum YamlValue {
    Null,
    String(String),
    Bool(bool),
    Number,
    Object(Vec<(String, YamlValue)>),
    Array,
}

fn strip_comment(text: &str) -> &str {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'#' && (index == 0 || bytes[index - 1].is_ascii_whitespace()) {
            return &text[..index];
        }
        index += 1;
    }
    text
}

fn looks_like_number(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut index = 0usize;
    if bytes[index] == b'+' || bytes[index] == b'-' {
        index += 1;
    }
    let digits_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index == digits_start {
        return false;
    }
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
    }
    if index < bytes.len() && (bytes[index] == b'e' || bytes[index] == b'E') {
        index += 1;
        if index < bytes.len() && (bytes[index] == b'+' || bytes[index] == b'-') {
            index += 1;
        }
        let exp_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == exp_start {
            return false;
        }
    }
    index == bytes.len()
}

fn parse_double_quoted(text: &str) -> Result<(String, &str), ()> {
    let mut out = String::new();
    let mut chars = text[1..].char_indices();
    let mut end = None;
    while let Some((offset, character)) = chars.next() {
        match character {
            '"' => {
                end = Some(1 + offset + 1);
                break;
            }
            '\\' => match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, 'r')) => out.push('\r'),
                Some((_, 't')) => out.push('\t'),
                Some((_, '0')) => out.push('\0'),
                Some((_, '"')) => out.push('"'),
                Some((_, '\\')) => out.push('\\'),
                Some((_, '/')) => out.push('/'),
                Some((_, other)) => out.push(other),
                None => return Err(()),
            },
            other => out.push(other),
        }
    }
    let Some(end) = end else {
        return Err(());
    };
    let rest = js_trim(strip_comment(&text[end..]));
    if !rest.is_empty() {
        return Err(());
    }
    Ok((out, &text[end..]))
}

fn parse_single_quoted(text: &str) -> Result<(String, &str), ()> {
    let mut out = String::new();
    let mut chars = text[1..].char_indices().peekable();
    let mut end = None;
    while let Some((offset, character)) = chars.next() {
        if character == '\'' {
            if let Some(&(_, '\'')) = chars.peek() {
                chars.next();
                out.push('\'');
                continue;
            }
            end = Some(1 + offset + 1);
            break;
        }
        out.push(character);
    }
    let Some(end) = end else {
        return Err(());
    };
    let rest = js_trim(strip_comment(&text[end..]));
    if !rest.is_empty() {
        return Err(());
    }
    Ok((out, &text[end..]))
}

fn matching_delimiter(text: &str, open: u8, close: u8) -> bool {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut in_single = false;
    let mut in_double = false;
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
                in_single = false;
            }
        } else if byte == b'"' {
            in_double = true;
        } else if byte == b'\'' {
            in_single = true;
        } else if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
            if depth == 0 {
                let rest = js_trim(strip_comment(&text[index + 1..]));
                return rest.is_empty();
            }
        }
        index += 1;
    }
    false
}

fn parse_inline_value(text: &str) -> Result<YamlValue, ()> {
    let text = text.trim_end();
    if text.is_empty() {
        return Ok(YamlValue::Null);
    }
    if text.starts_with('"') {
        return Ok(YamlValue::String(parse_double_quoted(text)?.0));
    }
    if text.starts_with('\'') {
        return Ok(YamlValue::String(parse_single_quoted(text)?.0));
    }
    if text.starts_with('[') {
        if !matching_delimiter(text, b'[', b']') {
            return Err(());
        }
        return Ok(YamlValue::Array);
    }
    if text.starts_with('{') {
        if !matching_delimiter(text, b'{', b'}') {
            return Err(());
        }
        return Ok(YamlValue::Object(Vec::new()));
    }
    let plain = js_trim(strip_comment(text));
    if plain.is_empty() || plain == "~" || plain.eq_ignore_ascii_case("null") {
        return Ok(YamlValue::Null);
    }
    if plain.eq_ignore_ascii_case("true") {
        return Ok(YamlValue::Bool(true));
    }
    if plain.eq_ignore_ascii_case("false") {
        return Ok(YamlValue::Bool(false));
    }
    if looks_like_number(plain) {
        return Ok(YamlValue::Number);
    }
    Ok(YamlValue::String(plain.to_owned()))
}

fn fold_block(lines: &[String], folded: bool, chomp_strip: bool) -> String {
    let mut result = String::new();
    if !folded {
        result = lines.join("\n");
        if !chomp_strip {
            result.push('\n');
        }
        return result;
    }
    for line in lines {
        if line.is_empty() {
            result.push('\n');
            continue;
        }
        if !result.is_empty() && !result.ends_with('\n') {
            result.push(' ');
        }
        result.push_str(line);
    }
    if !chomp_strip && !result.ends_with('\n') {
        result.push('\n');
    }
    result
}

fn parse_yaml_document(text: &str) -> Result<YamlValue, ()> {
    let lines: Vec<&str> = text.lines().collect();
    let Some(first_index) = lines
        .iter()
        .position(|line| !js_trim(line).is_empty() && !js_trim(line).starts_with('#'))
    else {
        return Ok(YamlValue::Object(Vec::new()));
    };
    let first_trimmed = js_trim(lines[first_index]);
    if first_trimmed.starts_with('[') || first_trimmed.starts_with('{') {
        return parse_inline_value(first_trimmed);
    }
    if !first_trimmed.contains(':') {
        return parse_inline_value(first_trimmed);
    }
    let mut pairs: Vec<(String, YamlValue)> = Vec::new();
    let mut index = first_index;
    while index < lines.len() {
        let raw = lines[index];
        let trimmed = js_trim(raw);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            index += 1;
            continue;
        }
        if trimmed.starts_with('-') {
            return Err(());
        }
        let Some(colon) = raw.find(':') else {
            return Err(());
        };
        let key = js_trim(&raw[..colon]).to_owned();
        if key.is_empty() {
            return Err(());
        }
        let indent = raw.len() - raw.trim_start().len();
        let value_part = raw[colon + 1..].trim_start();
        if value_part.starts_with('>') || value_part.starts_with('|') {
            let indicator = value_part.split_whitespace().next().unwrap_or(value_part);
            let folded = indicator.starts_with('>');
            let chomp_strip = indicator.contains('-');
            index += 1;
            let mut content: Vec<String> = Vec::new();
            let mut base_indent: Option<usize> = None;
            while index < lines.len() {
                let line = lines[index];
                if line.trim().is_empty() {
                    content.push(String::new());
                    index += 1;
                    continue;
                }
                let line_indent = line.len() - line.trim_start().len();
                if line_indent <= indent {
                    break;
                }
                let base = match base_indent {
                    Some(base) => base,
                    None => {
                        base_indent = Some(line_indent);
                        line_indent
                    }
                };
                let cut = base.min(line_indent);
                content.push(line[cut..].to_owned());
                index += 1;
            }
            pairs.push((
                key,
                YamlValue::String(fold_block(&content, folded, chomp_strip)),
            ));
            continue;
        }
        let value = parse_inline_value(value_part)?;
        pairs.push((key, value));
        index += 1;
    }
    Ok(YamlValue::Object(pairs))
}

fn decode_nullable_string(value: &YamlValue) -> Option<Option<String>> {
    match value {
        YamlValue::Null => Some(None),
        YamlValue::String(text) => Some(Some(text.clone())),
        _ => None,
    }
}

fn decode_skill_frontmatter(value: &YamlValue) -> Option<SkillFrontmatter> {
    let YamlValue::Object(pairs) = value else {
        return None;
    };
    let mut name = None;
    let mut description = None;
    for (key, value) in pairs {
        match key.as_str() {
            "name" => name = decode_nullable_string(value)?,
            "description" => description = decode_nullable_string(value)?,
            _ => {}
        }
    }
    Some(SkillFrontmatter { name, description })
}

struct SkillMetadata {
    name: String,
    description: Option<String>,
}

fn parse_skill_frontmatter(contents: &str, file_name: &str) -> Option<SkillMetadata> {
    let start = contents.find("---")?;
    let end = start + 3 + contents.get(start + 3..)?.find("---")?;
    let body = js_trim(contents.get(start + 3..end)?);
    let document = parse_yaml_document(body).ok()?;
    let frontmatter = decode_skill_frontmatter(&document)?;
    let fallback_name = match file_name.get(..file_name.len().saturating_sub(3)) {
        Some(name) => name.to_owned(),
        None => String::new(),
    };
    let name = match frontmatter.name {
        Some(name) if !name.is_empty() => name,
        _ => fallback_name,
    };
    let description = frontmatter
        .description
        .map(|text| js_trim(&text).to_owned())
        .filter(|text| !text.is_empty());
    // Native names are not trimmed. Do not rename one to fit the picker contract.
    if name.is_empty() || name != js_trim(&name) {
        return None;
    }
    Some(SkillMetadata { name, description })
}

/// The native loader orders child paths with Go's URL.EscapedPath encoding.
fn skill_path_sort_key(entry: &str) -> String {
    let mut out = String::new();
    for byte in entry.as_bytes() {
        let character = *byte as char;
        if character.is_ascii_alphanumeric()
            || matches!(
                character,
                ';' | ',' | '/' | ':' | '@' | '&' | '=' | '+' | '$' | '-' | '_' | '.' | '~'
            )
        {
            out.push(character);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

const DASH: u8 = 0x2d;

/// Finds the byte offset after the second `---`, as parseSkillFrontmatter's indexOf calls do.
struct FrontmatterEndFinder {
    bytes_seen: usize,
    dashes: usize,
    markers: usize,
}

impl FrontmatterEndFinder {
    fn new() -> Self {
        Self {
            bytes_seen: 0,
            dashes: 0,
            markers: 0,
        }
    }

    fn find(&mut self, chunk: &[u8]) -> Option<usize> {
        for byte in chunk {
            self.bytes_seen += 1;
            self.dashes = if *byte == DASH { self.dashes + 1 } else { 0 };
            if self.dashes == 3 {
                self.dashes = 0;
                self.markers += 1;
                if self.markers == 2 {
                    return Some(self.bytes_seen);
                }
            }
        }
        None
    }
}

fn make_frontmatter_end_finder() -> FrontmatterEndFinder {
    FrontmatterEndFinder::new()
}

/// Reads through the frontmatter only, so skill bodies do not spend the scan budget.
fn read_skill_frontmatter(
    skill_path: &str,
    budget: &mut ScanBudget,
) -> Result<Option<String>, AntigravitySkillsProbeError> {
    let path = Path::new(skill_path);
    let info = match read_if_present(fs::metadata(path), skill_path)? {
        Some(info) => info,
        None => return Ok(None),
    };
    if !info.is_file() {
        return Ok(None);
    }
    let byte_limit = MAX_SKILL_BYTES.min(budget.remaining_bytes);
    let max_read = if byte_limit >= 0 {
        byte_limit.saturating_add(1)
    } else {
        0
    };
    let mut finder = make_frontmatter_end_finder();
    let mut frontmatter_end: Option<usize> = None;
    let mut bytes: Vec<u8> = Vec::new();
    if max_read > 0 {
        let mut file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(probe_error(
                    "filesystem-error",
                    skill_path,
                    Some(error.to_string()),
                ));
            }
        };
        loop {
            let remaining = max_read - bytes.len() as i64;
            if remaining <= 0 {
                break;
            }
            let want = remaining.min(SKILL_READ_CHUNK_BYTES as i64) as usize;
            let mut chunk = vec![0u8; want];
            let read = match file.read(&mut chunk) {
                Ok(count) => count,
                Err(error) => {
                    return Err(probe_error(
                        "filesystem-error",
                        skill_path,
                        Some(error.to_string()),
                    ));
                }
            };
            if read == 0 {
                break;
            }
            chunk.truncate(read);
            let found = finder.find(&chunk);
            bytes.extend_from_slice(&chunk);
            if let Some(end) = found {
                frontmatter_end = Some(end);
                break;
            }
        }
    }
    budget.remaining_bytes -= bytes.len() as i64;
    let end = frontmatter_end.unwrap_or(bytes.len());
    if end as i64 > byte_limit {
        return Err(probe_error("scan-budget-exhausted", skill_path, None));
    }
    let slice = bytes.get(..end).unwrap_or(&bytes);
    Ok(Some(String::from_utf8_lossy(slice).into_owned()))
}

#[derive(Debug, Clone, Default)]
struct SkillEntryFilter {
    include_groups: Vec<Vec<String>>,
    exclude_names: Vec<String>,
}

fn matches_skill_filter(entry: &str, filter: &SkillEntryFilter) -> bool {
    for group in &filter.include_groups {
        if !group.iter().any(|allowed| allowed == entry) {
            return false;
        }
    }
    !filter
        .exclude_names
        .iter()
        .any(|excluded| excluded == entry)
}

fn narrow_skill_filter(parent: &SkillEntryFilter, entry: &SkillConfigEntry) -> SkillEntryFilter {
    let mut include_groups = parent.include_groups.clone();
    if let Some(include_only) = &entry.include_only
        && !include_only.is_empty()
    {
        include_groups.push(include_only.clone());
    }
    let mut exclude_names = parent.exclude_names.clone();
    if let Some(exclude) = &entry.exclude
        && !exclude.is_empty()
    {
        exclude_names.extend(exclude.iter().cloned());
    }
    SkillEntryFilter {
        include_groups,
        exclude_names,
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut components: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match components.last() {
                Some(Component::Normal(_)) => {
                    components.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => components.push(component),
            },
            other => components.push(other),
        }
    }
    let mut result = PathBuf::new();
    for component in components {
        result.push(component.as_os_str());
    }
    if result.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        result
    }
}

/// `path.resolve`: absolute paths resolve to themselves, relative paths against the base.
fn resolve_path(base: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        normalize_path(path)
    } else {
        normalize_path(&base.join(path))
    }
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        normalize_path(path)
    } else {
        match std::env::current_dir() {
            Ok(current) => normalize_path(&current.join(path)),
            Err(_) => normalize_path(path),
        }
    }
}

/// agy does not expand ~, so a ~/ path stays relative to the config file.
fn resolve_skills_config_path(raw_path: &str, base_dir: &Path) -> PathBuf {
    resolve_path(base_dir, raw_path)
}

fn decode_optional_string_array(value: Option<&Value>) -> Option<Option<Vec<String>>> {
    match value {
        None => Some(None),
        Some(Value::Null) => Some(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(item.as_str()?.to_owned());
            }
            Some(Some(out))
        }
        _ => None,
    }
}

fn decode_skill_config_entry(value: &Value) -> Option<SkillConfigEntry> {
    let object = value.as_object()?;
    let path = object.get("path")?.as_str()?.to_owned();
    let include_only = decode_optional_string_array(object.get("include_only"))?;
    let exclude = decode_optional_string_array(object.get("exclude"))?;
    Some(SkillConfigEntry {
        path,
        include_only,
        exclude,
    })
}

fn decode_skill_config_entries(value: Option<&Value>) -> Option<Vec<SkillConfigEntry>> {
    match value {
        None => Some(Vec::new()),
        Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(decode_skill_config_entry(item)?);
            }
            Some(out)
        }
        _ => None,
    }
}

fn decode_skills_config(raw: &str) -> Option<SkillsConfig> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let object = value.as_object()?;
    let inherits = decode_skill_config_entries(object.get("inherits"))?;
    let entries = decode_skill_config_entries(object.get("entries"))?;
    Some(SkillsConfig { inherits, entries })
}

fn decode_plugin_preferences(raw: &str) -> Option<PluginPreferences> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let object = value.as_object()?;
    let plugins = match object.get("plugins") {
        None => None,
        Some(Value::Object(entries)) => {
            let mut out = HashMap::new();
            for (name, plugin) in entries {
                let plugin_object = plugin.as_object()?;
                let enabled = match plugin_object.get("enabled") {
                    None => None,
                    Some(Value::Bool(enabled)) => Some(*enabled),
                    Some(_) => return None,
                };
                out.insert(name.clone(), enabled);
            }
            Some(out)
        }
        Some(_) => return None,
    };
    Some(PluginPreferences { plugins })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanMode {
    Directory,
    AgentRoot,
    Child,
    Manifest,
}

struct Scanner {
    budget: ScanBudget,
    skills: HashMap<String, Value>,
}

impl Scanner {
    fn add_skill_file(
        &mut self,
        skill_path: &Path,
        scope: &str,
        plugin_name: Option<&str>,
    ) -> Result<(), AntigravitySkillsProbeError> {
        let file_name = match skill_path.file_name() {
            Some(name) => name.to_string_lossy().into_owned(),
            None => return Ok(()),
        };
        if file_name.to_lowercase() != "skill.md" || !file_name.ends_with(".md") {
            return Ok(());
        }
        let path_string = skill_path.to_string_lossy().into_owned();
        let contents = match read_skill_frontmatter(&path_string, &mut self.budget)? {
            Some(contents) => contents,
            None => return Ok(()),
        };
        let Some(skill) = parse_skill_frontmatter(&contents, &file_name) else {
            return Ok(());
        };
        if self.skills.contains_key(&skill.name) {
            return Ok(());
        }
        let mut object = Map::new();
        object.insert("name".to_owned(), Value::String(skill.name.clone()));
        if let Some(description) = skill.description {
            object.insert("description".to_owned(), Value::String(description));
        }
        object.insert("path".to_owned(), Value::String(path_string));
        object.insert("scope".to_owned(), Value::String(scope.to_owned()));
        object.insert("enabled".to_owned(), Value::Bool(true));
        if let Some(plugin_name) = plugin_name {
            object.insert(
                "displayName".to_owned(),
                Value::String(format!("{plugin_name}:{}", skill.name)),
            );
        }
        self.skills.insert(skill.name, Value::Object(object));
        Ok(())
    }

    fn scan_directory(
        &mut self,
        directory: &Path,
        scope: &str,
        mode: ScanMode,
        filter: &SkillEntryFilter,
        plugin_name: Option<&str>,
    ) -> Result<(), AntigravitySkillsProbeError> {
        let path_string = directory.to_string_lossy().into_owned();
        let info = read_if_present(fs::metadata(directory), &path_string)?;
        if mode == ScanMode::Manifest && info.as_ref().is_some_and(fs::Metadata::is_file) {
            if self.budget.remaining_entries == 0 {
                return Err(probe_error("scan-budget-exhausted", path_string, None));
            }
            self.budget.remaining_entries -= 1;
            let parent_name = directory
                .parent()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if matches_skill_filter(&parent_name, filter) {
                self.add_skill_file(directory, scope, plugin_name)?;
            }
            return Ok(());
        }
        let Some(info) = info else {
            return Ok(());
        };
        if !info.is_dir() {
            return Ok(());
        }
        let entries = match read_if_present(fs::read_dir(directory), &path_string)? {
            Some(read_dir) => {
                let mut names = Vec::new();
                for entry in read_dir {
                    match entry {
                        Ok(entry) => {
                            names.push(entry.file_name().to_string_lossy().into_owned());
                        }
                        Err(error) => {
                            return Err(probe_error(
                                "filesystem-error",
                                path_string,
                                Some(error.to_string()),
                            ));
                        }
                    }
                }
                names
            }
            None => return Ok(()),
        };
        if entries.len() as i64 > self.budget.remaining_entries {
            return Err(probe_error("scan-budget-exhausted", path_string, None));
        }
        self.budget.remaining_entries -= entries.len() as i64;

        let mut sorted_entries = entries;
        sorted_entries.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
        let skill_file_name = sorted_entries
            .iter()
            .find(|entry| entry.to_lowercase() == "skill.md")
            .cloned();
        if let Some(skill_file_name) = skill_file_name
            && (mode != ScanMode::AgentRoot || skill_file_name.ends_with(".md"))
        {
            let directory_name = directory
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if matches_skill_filter(&directory_name, filter) {
                self.add_skill_file(&directory.join(&skill_file_name), scope, plugin_name)?;
            }
            return Ok(());
        }
        if mode != ScanMode::Child {
            let empty = SkillEntryFilter::default();
            let mut children: Vec<(String, String)> = sorted_entries
                .into_iter()
                .filter(|entry| matches_skill_filter(entry, filter))
                .map(|entry| {
                    let key = skill_path_sort_key(&entry);
                    (entry, key)
                })
                .collect();
            children.sort_by(|left, right| left.1.cmp(&right.1));
            for (entry, _) in children {
                self.scan_directory(
                    &directory.join(entry),
                    scope,
                    ScanMode::Child,
                    &empty,
                    plugin_name,
                )?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_skills_config(
        &mut self,
        config_path: &Path,
        base_dir: &Path,
        scope: &str,
        filter: &SkillEntryFilter,
        visited_configs: &HashSet<PathBuf>,
        depth: usize,
    ) -> Result<(), AntigravitySkillsProbeError> {
        if depth > MAX_INHERIT_DEPTH {
            return Ok(());
        }
        let resolved_config_path = absolute_path(config_path);
        if visited_configs.contains(&resolved_config_path) {
            return Ok(());
        }
        let resolved_string = resolved_config_path.to_string_lossy().into_owned();
        let config_info = read_if_present(fs::metadata(&resolved_config_path), &resolved_string)?;
        let Some(config_info) = config_info else {
            return Ok(());
        };
        if !config_info.is_file() {
            return Ok(());
        }
        let byte_limit = MAX_SKILL_BYTES.min(self.budget.remaining_bytes);
        if config_info.len() as i64 > byte_limit {
            return Err(probe_error("scan-budget-exhausted", resolved_string, None));
        }
        let raw =
            match read_if_present(fs::read_to_string(&resolved_config_path), &resolved_string)? {
                Some(raw) => raw,
                None => return Ok(()),
            };
        self.budget.remaining_bytes -= raw.len() as i64;
        let Some(parsed) = decode_skills_config(&raw) else {
            return Ok(());
        };
        let mut next_visited = visited_configs.clone();
        next_visited.insert(resolved_config_path.clone());
        for inherited in &parsed.inherits {
            let inherited_path = resolve_skills_config_path(&inherited.path, base_dir);
            let inherited_base = inherited_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let next_filter = narrow_skill_filter(filter, inherited);
            self.scan_skills_config(
                &inherited_path,
                &inherited_base,
                scope,
                &next_filter,
                &next_visited,
                depth + 1,
            )?;
        }
        for entry in &parsed.entries {
            let entry_directory = resolve_skills_config_path(&entry.path, base_dir);
            let next_filter = narrow_skill_filter(filter, entry);
            self.scan_directory(
                &entry_directory,
                scope,
                ScanMode::Manifest,
                &next_filter,
                None,
            )?;
        }
        Ok(())
    }
}

fn locale_compare(left: &str, right: &str) -> Ordering {
    // Tests only sort ASCII names; use a case-insensitive primary key like en-US collation.
    match left.to_lowercase().cmp(&right.to_lowercase()) {
        Ordering::Equal => left.cmp(right),
        ordering => ordering,
    }
}

/// Keep read errors typed so workspace snapshots cannot cache partial results.
pub fn discover_antigravity_skills(
    cwd: &str,
    user_home: &str,
    profile_directory: &str,
) -> Result<Vec<Value>, AntigravitySkillsProbeError> {
    let cwd_path = PathBuf::from(cwd);
    let user_home_path = PathBuf::from(user_home);
    let gemini_home = user_home_path.join(".gemini");
    let [config_skills, cli_skills] =
        antigravity_user_skill_directories(&gemini_home.to_string_lossy());
    let roots: Vec<(PathBuf, &'static str, bool)> = vec![
        (PathBuf::from(config_skills), "user", false),
        (resolve_path(&cwd_path, ".gemini/skills"), "project", false),
        (PathBuf::from(cli_skills), "user", false),
        (resolve_path(&cwd_path, ".agents/skills"), "project", true),
        (resolve_path(&cwd_path, ".agent/skills"), "project", true),
    ];
    let mut scanner = Scanner {
        budget: ScanBudget {
            remaining_bytes: MAX_SCAN_BYTES,
            remaining_entries: MAX_SCAN_ENTRIES,
        },
        skills: HashMap::new(),
    };
    let empty_filter = SkillEntryFilter::default();
    for (directory, scope, agent_root) in &roots {
        scanner.scan_directory(
            directory,
            scope,
            if *agent_root {
                ScanMode::AgentRoot
            } else {
                ScanMode::Directory
            },
            &empty_filter,
            None,
        )?;
    }

    let config_dirs = [
        (
            resolve_path(&cwd_path, ".agents/skills.json"),
            cwd_path.clone(),
            "project",
        ),
        (
            resolve_path(&cwd_path, ".agent/skills.json"),
            cwd_path.clone(),
            "project",
        ),
        (
            gemini_home.join("config").join("skills.json"),
            gemini_home.join("config"),
            "user",
        ),
    ];
    for (config_path, base_dir, scope) in &config_dirs {
        scanner.scan_skills_config(
            config_path,
            base_dir,
            scope,
            &empty_filter,
            &HashSet::new(),
            0,
        )?;
    }

    let profile_path = PathBuf::from(profile_directory);
    let plugins_directory = profile_path.join("config").join("plugins");
    let plugins_string = plugins_directory.to_string_lossy().into_owned();
    let plugins = match read_if_present(fs::read_dir(&plugins_directory), &plugins_string)? {
        Some(read_dir) => {
            let mut names = Vec::new();
            for entry in read_dir {
                match entry {
                    Ok(entry) => {
                        names.push(entry.file_name().to_string_lossy().into_owned());
                    }
                    Err(error) => {
                        return Err(probe_error(
                            "filesystem-error",
                            plugins_string,
                            Some(error.to_string()),
                        ));
                    }
                }
            }
            names
        }
        None => Vec::new(),
    };
    if !plugins.is_empty() {
        let config_path = profile_path.join("config").join("config.json");
        let config_string = config_path.to_string_lossy().into_owned();
        let config_info = read_if_present(fs::metadata(&config_path), &config_string)?;
        if let Some(info) = &config_info
            && info.is_file()
            && info.len() as i64 > MAX_SKILL_BYTES
        {
            return Err(probe_error("scan-budget-exhausted", config_string, None));
        }
        let config = if config_info.as_ref().is_some_and(fs::Metadata::is_file) {
            read_if_present(fs::read_to_string(&config_path), &config_string)?
        } else {
            None
        };
        let preferences = config.as_deref().and_then(decode_plugin_preferences);
        let mut disabled: HashSet<String> = HashSet::new();
        if let Some(preferences) = preferences
            && let Some(plugins) = preferences.plugins
        {
            for (name, enabled) in plugins {
                if enabled == Some(false) {
                    disabled.insert(name);
                }
            }
        }
        let mut sorted_plugins = plugins;
        sorted_plugins.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
        for plugin in sorted_plugins {
            if disabled.contains(&plugin) {
                continue;
            }
            let plugin_directory = plugins_directory.join(&plugin);
            let plugin_string = plugin_directory.to_string_lossy().into_owned();
            let info = read_if_present(fs::metadata(&plugin_directory), &plugin_string)?;
            let Some(info) = info else {
                continue;
            };
            if !info.is_dir() {
                continue;
            }
            scanner.scan_directory(
                &plugin_directory.join("skills"),
                "user",
                ScanMode::Directory,
                &empty_filter,
                Some(&plugin),
            )?;
        }
    }

    let mut skills: Vec<Value> = scanner.skills.into_values().collect();
    skills.sort_by(|left, right| {
        let left_name = left.get("name").and_then(Value::as_str).unwrap_or("");
        let right_name = right.get("name").and_then(Value::as_str).unwrap_or("");
        locale_compare(left_name, right_name)
    });
    Ok(skills)
}

#[cfg(test)]
mod tests {
    use std::io;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

    struct Workspace {
        _directory: tempfile::TempDir,
        cwd: String,
        user_home: String,
        profile_directory: String,
    }

    fn workspace() -> io::Result<Workspace> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let join = |parts: &[&str]| {
            let mut path = root.to_path_buf();
            for part in parts {
                path.push(part);
            }
            path.to_string_lossy().into_owned()
        };
        Ok(Workspace {
            cwd: join(&["workspace"]),
            user_home: join(&["home"]),
            profile_directory: join(&["profile"]),
            _directory: directory,
        })
    }

    fn write_skill(directory: impl AsRef<Path>, contents: &str) -> io::Result<String> {
        fs::create_dir_all(directory.as_ref())?;
        let skill_path = directory.as_ref().join("SKILL.md");
        fs::write(&skill_path, contents)?;
        Ok(skill_path.to_string_lossy().into_owned())
    }

    fn discover(workspace: &Workspace) -> Result<Vec<Value>, AntigravitySkillsProbeError> {
        discover_antigravity_skills(
            &workspace.cwd,
            &workspace.user_home,
            &workspace.profile_directory,
        )
    }

    fn path_join(base: &str, parts: &[&str]) -> String {
        let mut path = PathBuf::from(base);
        for part in parts {
            path.push(part);
        }
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn does_not_read_user_skills_from_a_nested_project_or_from_tilde_agents() -> TestResult {
        let input = workspace()?;
        let nested = path_join(&input.user_home, &["AI", "Projects", "Something"]);
        let skill_path = write_skill(
            path_join(&input.user_home, &[".gemini", "config", "skills", "review"]),
            "---\nname: review\ndescription: Review changes.\n---\n",
        )?;
        write_skill(
            path_join(&input.user_home, &[".agents", "skills", "ignored"]),
            "---\nname: ignored\n---\n",
        )?;
        assert_eq!(
            discover_antigravity_skills(&nested, &input.user_home, &input.profile_directory)?,
            vec![json!({
                "name": "review",
                "description": "Review changes.",
                "path": skill_path,
                "scope": "user",
                "enabled": true
            })]
        );
        let from_home = discover_antigravity_skills(
            &input.user_home,
            &input.user_home,
            &input.profile_directory,
        )?;
        let pairs: Vec<Value> = from_home
            .iter()
            .map(|skill| json!([skill["name"], skill["scope"]]))
            .collect();
        assert_eq!(
            pairs,
            vec![json!(["ignored", "project"]), json!(["review", "user"])]
        );
        Ok(())
    }

    #[test]
    fn reads_skill_names_descriptions_and_paths_from_the_current_native_roots() -> TestResult {
        let input = workspace()?;
        let roots = [
            (
                path_join(&input.user_home, &[".gemini", "config", "skills"]),
                "user",
            ),
            (path_join(&input.cwd, &[".gemini", "skills"]), "project"),
            (
                path_join(&input.user_home, &[".gemini", "antigravity-cli", "skills"]),
                "user",
            ),
            (path_join(&input.cwd, &[".agents", "skills"]), "project"),
        ];
        let mut expected = Vec::new();
        for (index, (root, scope)) in roots.iter().enumerate() {
            let name = format!("review-{index}");
            let description = format!("Review changes in root {index}.");
            let skill_path = write_skill(
                Path::new(root).join(&name),
                &format!("---\nname: {name}\ndescription: {description}\n---\n# Review\n"),
            )?;
            expected.push(json!({
                "name": name,
                "description": description,
                "path": skill_path,
                "scope": scope,
                "enabled": true
            }));
        }
        assert_eq!(discover(&input)?, expected);
        Ok(())
    }

    #[test]
    fn reads_skills_from_enabled_plugins_in_the_instances_antigravity_profile() -> TestResult {
        let workspace_input = workspace()?;
        let profile_directory = path_join(
            &workspace_input.user_home,
            &["t3", "providers", "antigravity", "p"],
        );
        let plugins = path_join(&profile_directory, &["config", "plugins"]);
        for plugin in ["demo", "off"] {
            write_skill(
                Path::new(&plugins)
                    .join(plugin)
                    .join("skills")
                    .join(format!("{plugin}-skill")),
                &format!("---\nname: {plugin}-skill\ndescription: From {plugin}.\n---\n"),
            )?;
        }
        fs::write(
            Path::new(&profile_directory)
                .join("config")
                .join("config.json"),
            json!({"plugins": {"off": {"enabled": false}}}).to_string(),
        )?;
        fs::write(Path::new(&plugins).join(".DS_Store"), "x")?;
        let skills = discover_antigravity_skills(
            &workspace_input.cwd,
            &workspace_input.user_home,
            &profile_directory,
        )?;
        let pairs: Vec<Value> = skills
            .iter()
            .map(|skill| json!({"name": skill["name"], "displayName": skill["displayName"]}))
            .collect();
        assert_eq!(
            pairs,
            vec![json!({"name": "demo-skill", "displayName": "demo:demo-skill"})]
        );
        Ok(())
    }

    #[test]
    fn uses_native_root_order_for_duplicate_names() -> TestResult {
        let input = workspace()?;
        let roots = [
            path_join(&input.user_home, &[".gemini", "config", "skills"]),
            path_join(&input.cwd, &[".gemini", "skills"]),
            path_join(&input.user_home, &[".gemini", "antigravity-cli", "skills"]),
            path_join(&input.cwd, &[".agents", "skills"]),
            path_join(&input.cwd, &[".agent", "skills"]),
        ];
        for (index, root) in roots.iter().enumerate() {
            write_skill(
                Path::new(root).join(format!("copy-{index}")),
                &format!("---\nname: review\ndescription: Copy {index}.\n---\n"),
            )?;
        }
        for (index, root) in roots.iter().enumerate() {
            let skills = discover(&input)?;
            assert_eq!(skills.len(), 1);
            assert_eq!(
                skills[0]["path"],
                json!(path_join(root, &[&format!("copy-{index}"), "SKILL.md"]))
            );
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn loads_a_root_skill_without_scanning_its_children() -> TestResult {
        let input = workspace()?;
        let root = path_join(&input.cwd, &[".agents", "skills"]);
        let skill_path = write_skill(&root, "---\nname: root-skill\n---\n")?;
        write_skill(
            Path::new(&root).join("child"),
            "---\nname: child-skill\n---\n",
        )?;
        assert_eq!(
            discover(&input)?,
            vec![json!({
                "name": "root-skill",
                "path": skill_path,
                "scope": "project",
                "enabled": true
            })]
        );
        fs::write(&skill_path, "---\nname: [invalid\n---\n")?;
        assert_eq!(discover(&input)?, Vec::<Value>::new());
        Ok(())
    }

    #[test]
    fn uses_the_filename_when_valid_frontmatter_has_no_name() -> TestResult {
        let input = workspace()?;
        let skill_path = write_skill(
            path_join(&input.cwd, &[".agents", "skills", "not-the-name"]),
            "---\n---\n# Skill body\n",
        )?;
        assert_eq!(
            discover(&input)?,
            vec![json!({
                "name": "SKILL",
                "path": skill_path,
                "scope": "project",
                "enabled": true
            })]
        );
        let lower_case_path = path_join(
            &path_join(&input.cwd, &[".agents", "skills", "not-the-name"]),
            &["skill.md"],
        );
        fs::rename(&skill_path, &lower_case_path)?;
        assert_eq!(
            discover(&input)?,
            vec![json!({
                "name": "skill",
                "path": lower_case_path,
                "scope": "project",
                "enabled": true
            })]
        );
        let upper_extension = path_join(
            &path_join(&input.cwd, &[".agents", "skills", "not-the-name"]),
            &["SKILL.MD"],
        );
        fs::rename(&lower_case_path, &upper_extension)?;
        assert_eq!(discover(&input)?, Vec::<Value>::new());
        Ok(())
    }

    #[test]
    fn accepts_native_metadata_delimiters_after_leading_text() -> TestResult {
        let input = workspace()?;
        let skill_path = write_skill(
            path_join(&input.cwd, &[".agents", "skills", "review"]),
            "Leading text.---\nname: review\ndescription: null\n---Skill body.",
        )?;
        assert_eq!(
            discover(&input)?,
            vec![json!({
                "name": "review",
                "path": skill_path,
                "scope": "project",
                "enabled": true
            })]
        );
        Ok(())
    }

    #[test]
    fn ignores_invalid_files_and_deeper_directories_but_keeps_native_hidden_skills() -> TestResult {
        let input = workspace()?;
        let root = path_join(&input.cwd, &[".agents", "skills"]);
        for (name, contents) in [
            ("plain", "# Missing frontmatter\n"),
            ("broken", "---\nname: [unclosed\n---\n"),
            ("scalar", "---\n42\n---\n"),
            ("wrong-type", "---\nname: invalid\ndescription: {}\n---\n"),
            ("blank-name", "---\nname: \" \"\n---\n"),
        ] {
            write_skill(Path::new(&root).join(name), contents)?;
        }
        write_skill(
            Path::new(&root).join("nested").join("deep"),
            "---\nname: too-deep\n---\n",
        )?;
        write_skill(
            path_join(&input.cwd, &[".claude", "skills", "wrong-provider"]),
            "---\nname: wrong-provider\n---\n",
        )?;
        fs::create_dir_all(Path::new(&root).join(".not-a-skill"))?;
        fs::write(Path::new(&root).join("README.md"), "Not a skill.")?;
        fs::write(
            Path::new(&root).join("SKILL.MD"),
            "---\nname: uppercase\n---\n",
        )?;
        let skill_path = write_skill(
            Path::new(&root).join(".native-hidden-skill"),
            "---\nname: native-name\ndescription: >\n  Review the code\n  and run tests.\n---\n",
        )?;
        assert_eq!(
            discover(&input)?,
            vec![json!({
                "name": "native-name",
                "description": "Review the code and run tests.",
                "path": skill_path,
                "scope": "project",
                "enabled": true
            })]
        );
        Ok(())
    }

    #[test]
    fn uses_native_uri_order_within_a_root_and_skips_an_invalid_higher_root() -> TestResult {
        let input = workspace()?;
        let root = path_join(&input.cwd, &[".agents", "skills"]);
        write_skill(
            path_join(&input.user_home, &[".gemini", "config", "skills", "review"]),
            "---\nname: [invalid\n---\n",
        )?;
        let native_order = [" space-copy", "!-copy", "\u{f8}-copy", "a-copy"];
        for name in native_order {
            write_skill(Path::new(&root).join(name), "---\nname: review\n---\n")?;
        }
        for name in native_order {
            assert_eq!(
                discover(&input)?,
                vec![json!({
                    "name": "review",
                    "path": path_join(&root, &[name, "SKILL.md"]),
                    "scope": "project",
                    "enabled": true
                })]
            );
            fs::remove_dir_all(Path::new(&root).join(name))?;
        }
        Ok(())
    }

    #[cfg(unix)]
    fn make_dir_symlink(target: &Path, link: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[cfg(windows)]
    fn make_dir_symlink(target: &Path, link: &Path) -> io::Result<()> {
        std::os::windows::fs::symlink_dir(target, link)
    }

    #[test]
    fn skips_a_symlink_loop_in_a_skills_folder() -> TestResult {
        let input = workspace()?;
        let root = path_join(&input.cwd, &[".agents", "skills"]);
        let skill_path = write_skill(&path_join(&root, &["review"]), "---\nname: review\n---\n")?;
        fs::create_dir_all(&root)?;
        let loop_a = Path::new(&root).join("loop-a");
        let loop_b = Path::new(&root).join("loop-b");
        if make_dir_symlink(&loop_b, &loop_a).is_err()
            || make_dir_symlink(&loop_a, &loop_b).is_err()
        {
            return Ok(());
        }
        assert_eq!(
            discover(&input)?,
            vec![json!({
                "name": "review",
                "path": skill_path,
                "scope": "project",
                "enabled": true
            })]
        );
        Ok(())
    }

    #[test]
    fn follows_directory_symlinks_used_to_install_shared_skills() -> TestResult {
        let input = workspace()?;
        let source_directory = path_join(&input.user_home, &["shared-review"]);
        write_skill(&source_directory, "---\nname: review\n---\n")?;
        let root = path_join(&input.cwd, &[".agents", "skills"]);
        let linked_directory = Path::new(&root).join("review");
        fs::create_dir_all(&root)?;
        if make_dir_symlink(Path::new(&source_directory), &linked_directory).is_err() {
            return Ok(());
        }
        assert_eq!(
            discover(&input)?,
            vec![json!({
                "name": "review",
                "path": linked_directory.join("SKILL.md").to_string_lossy(),
                "scope": "project",
                "enabled": true
            })]
        );
        Ok(())
    }

    #[test]
    fn does_not_spend_the_scan_budget_on_skill_bodies() -> TestResult {
        let input = workspace()?;
        let root = path_join(&input.user_home, &[".gemini", "config", "skills"]);
        let mut expected = Vec::new();
        for index in 0..9 {
            let name = format!("large-{index}");
            let description = format!("Large skill {index}. {}", "y".repeat(2_000));
            let body = "x".repeat(950_000);
            let skill_path = write_skill(
                Path::new(&root).join(&name),
                &format!("---\nname: {name}\ndescription: {description}\n---\n{body}"),
            )?;
            expected.push(json!({
                "name": name,
                "description": description,
                "path": skill_path,
                "scope": "user",
                "enabled": true
            }));
        }
        assert_eq!(discover(&input)?, expected);
        Ok(())
    }

    #[test]
    fn rejects_frontmatter_that_does_not_close_within_the_per_skill_limit() -> TestResult {
        let input = workspace()?;
        let root = path_join(&input.cwd, &[".agents", "skills"]);
        let large_body_path = write_skill(
            Path::new(&root).join("large-body"),
            &format!("---\nname: large-body\n---\n{}", "x".repeat(2_000_000)),
        )?;
        assert_eq!(
            discover(&input)?,
            vec![json!({
                "name": "large-body",
                "path": large_body_path,
                "scope": "project",
                "enabled": true
            })]
        );
        let skill_path = write_skill(
            Path::new(&root).join("oversized"),
            &format!(
                "---\nname: oversized\ndescription: {}\n---\n",
                "x".repeat(1_000_000)
            ),
        )?;
        let result = discover(&input);
        assert!(result.is_err(), "expected scan-budget-exhausted");
        let Err(error) = result else {
            return Ok(());
        };
        assert_eq!(error.reason, "scan-budget-exhausted");
        assert_eq!(error.path, skill_path);
        Ok(())
    }

    #[test]
    fn bounds_the_total_frontmatter_read_size_across_skills() -> TestResult {
        let input = workspace()?;
        let root = path_join(&input.cwd, &[".agents", "skills"]);
        for index in 0..9 {
            write_skill(
                Path::new(&root).join(format!("large-{index}")),
                &format!(
                    "---\nname: large-{index}\ndescription: {}\n---\n",
                    "x".repeat(900_000)
                ),
            )?;
        }
        let result = discover(&input);
        assert!(result.is_err(), "expected scan-budget-exhausted");
        let Err(error) = result else {
            return Ok(());
        };
        assert_eq!(error.reason, "scan-budget-exhausted");
        assert_eq!(error.path, path_join(&root, &["large-8", "SKILL.md"]));
        Ok(())
    }

    #[test]
    fn reads_skills_declared_in_global_and_workspace_skills_json_with_filters_and_inherits()
    -> TestResult {
        let input = workspace()?;
        let shared_skills = path_join(&input.user_home, &[".agents", "skills"]);
        let kept_path = write_skill(
            Path::new(&shared_skills).join("yagni"),
            "---\nname: yagni\ndescription: Keep it simple.\n---\n",
        )?;
        let experimental_path = write_skill(
            Path::new(&shared_skills).join("experimental-draft"),
            "---\nname: experimental-draft\n---\n",
        )?;
        let inherited_skills = path_join(&input.user_home, &["inherited-skills"]);
        let inherited_path = write_skill(
            Path::new(&inherited_skills).join("linter"),
            "---\nname: linter\n---\n",
        )?;
        write_skill(
            Path::new(&inherited_skills).join("skipped"),
            "---\nname: skipped\n---\n",
        )?;
        write_skill(
            Path::new(&inherited_skills).join("lint-draft"),
            "---\nname: lint-draft\n---\n",
        )?;
        let project_skills = path_join(&input.cwd, &["tools", "skills"]);
        let project_path = write_skill(
            Path::new(&project_skills).join("deploy"),
            "---\nname: deploy\n---\n",
        )?;
        write_skill(
            Path::new(&project_skills).join("internal"),
            "---\nname: internal\n---\n",
        )?;
        let release_path = write_skill(
            Path::new(&project_skills).join("public"),
            "---\nname: release\n---\n",
        )?;
        write_skill(
            Path::new(&project_skills).join("excluded"),
            "---\nname: excluded-root\n---\n",
        )?;
        let explicit_root = Path::new(&project_skills).join("explicit");
        write_skill(
            explicit_root.join("child"),
            "---\nname: not-discovered\n---\n",
        )?;
        fs::write(explicit_root.join("SKILL.MD"), "---\n---\n")?;
        write_skill(
            path_join(&input.user_home, &["tilde-skills", "tilde"]),
            "---\nname: tilde\n---\n",
        )?;

        let global_config_dir = path_join(&input.user_home, &[".gemini", "config"]);
        let inherited_config_path = path_join(&input.user_home, &["shared-skills.json"]);
        fs::create_dir_all(&global_config_dir)?;
        fs::create_dir_all(Path::new(&input.cwd).join(".agents"))?;
        fs::write(
            &inherited_config_path,
            json!({
                "inherits": [{"path": path_join(&global_config_dir, &["skills.json"])}],
                "entries": [{"path": inherited_skills}]
            })
            .to_string(),
        )?;
        fs::write(
            Path::new(&global_config_dir).join("skills.json"),
            json!({
                "inherits": [{
                    "path": inherited_config_path,
                    "include_only": ["linter", "lint-.*"]
                }],
                "entries": [
                    {"path": shared_skills, "exclude": ["experimental-.*"]},
                    {"path": "~/tilde-skills"}
                ]
            })
            .to_string(),
        )?;
        fs::write(
            Path::new(&input.cwd).join(".agents").join("skills.json"),
            json!({
                "entries": null,
                "inherits": [{"path": "workspace-skills.json", "include_only": null}]
            })
            .to_string(),
        )?;
        fs::write(
            Path::new(&input.cwd).join("workspace-skills.json"),
            json!({
                "inherits": null,
                "entries": [
                    {"path": "tools/skills/deploy/SKILL.md", "exclude": null},
                    {"path": "tools/skills/internal/SKILL.md", "exclude": ["internal"]},
                    {"path": "tools/skills/public", "include_only": ["public"]},
                    {"path": "tools/skills/excluded", "exclude": ["excluded"]},
                    {"path": "tools/skills/excluded", "include_only": ["public"]},
                    {"path": "tools/skills/explicit"}
                ]
            })
            .to_string(),
        )?;
        assert_eq!(
            discover(&input)?,
            vec![
                json!({
                    "name": "deploy",
                    "path": project_path,
                    "scope": "project",
                    "enabled": true
                }),
                json!({
                    "name": "experimental-draft",
                    "path": experimental_path,
                    "scope": "user",
                    "enabled": true
                }),
                json!({
                    "name": "linter",
                    "path": inherited_path,
                    "scope": "user",
                    "enabled": true
                }),
                json!({
                    "name": "release",
                    "path": release_path,
                    "scope": "project",
                    "enabled": true
                }),
                json!({
                    "name": "yagni",
                    "description": "Keep it simple.",
                    "path": kept_path,
                    "scope": "user",
                    "enabled": true
                })
            ]
        );
        Ok(())
    }
}
