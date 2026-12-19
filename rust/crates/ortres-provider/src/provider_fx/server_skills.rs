use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillRoot {
    pub relative: &'static str,
    pub rank: u8,
    pub follows_links: bool,
}

pub const FX_WORKSPACE_ROOTS: [SkillRoot; 7] = [
    SkillRoot {
        relative: ".fx/skills",
        rank: 1,
        follows_links: true,
    },
    SkillRoot {
        relative: "skills",
        rank: 1,
        follows_links: true,
    },
    SkillRoot {
        relative: ".opencode/skills",
        rank: 2,
        follows_links: true,
    },
    SkillRoot {
        relative: ".codex/skills",
        rank: 2,
        follows_links: true,
    },
    SkillRoot {
        relative: ".claude/skills",
        rank: 2,
        follows_links: true,
    },
    SkillRoot {
        relative: ".agents/skills",
        rank: 2,
        follows_links: true,
    },
    SkillRoot {
        relative: ".claw/skills",
        rank: 2,
        follows_links: true,
    },
];

pub const FX_HOME_ROOTS: [SkillRoot; 6] = [
    SkillRoot {
        relative: ".fx/skills",
        rank: 0,
        follows_links: false,
    },
    SkillRoot {
        relative: ".config/opencode/skills",
        rank: 2,
        follows_links: true,
    },
    SkillRoot {
        relative: ".codex/skills",
        rank: 2,
        follows_links: true,
    },
    SkillRoot {
        relative: ".claude/skills",
        rank: 2,
        follows_links: true,
    },
    SkillRoot {
        relative: ".agents/skills",
        rank: 2,
        follows_links: true,
    },
    SkillRoot {
        relative: ".claw/skills",
        rank: 2,
        follows_links: true,
    },
];

pub const MAX_FRONTMATTER_BYTES: usize = 64 * 1024;
pub const MAX_NAME_BYTES: usize = 256;
pub const BLOCK_DESCRIPTION_STYLES: [&str; 3] = [">", ">-", "|"];

pub fn encoder(value: &str) -> Vec<u8> {
    value.as_bytes().to_vec()
}

pub fn strict_decoder(value: &[u8]) -> Result<String, std::str::Utf8Error> {
    std::str::from_utf8(value).map(str::to_owned)
}

pub fn lenient_decoder(value: &[u8]) -> String {
    String::from_utf8_lossy(value).into_owned()
}

pub fn decode_skill_file(bytes: &[u8]) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut start = 0usize;
    loop {
        let newline = bytes[start..]
            .iter()
            .position(|byte| *byte == 0x0a)
            .map(|index| start + index);
        let end = newline.unwrap_or(bytes.len());
        let line = &bytes[start..end];
        match strict_decoder(line) {
            Ok(decoded) => lines.push(decoded),
            Err(_) => {
                let mut decoded = lenient_decoder(line);
                decoded.push('\u{0000}');
                lines.push(decoded);
            }
        }
        match newline {
            Some(position) => start = position + 1,
            None => return lines.join("\n"),
        }
    }
}

pub fn concat_bytes<I, B>(chunks: I) -> Vec<u8>
where
    I: IntoIterator<Item = B>,
    B: AsRef<[u8]>,
{
    let parts: Vec<B> = chunks.into_iter().collect();
    let total = parts.iter().map(|part| part.as_ref().len()).sum();
    let mut bytes = Vec::with_capacity(total);
    for part in parts {
        bytes.extend_from_slice(part.as_ref());
    }
    bytes
}

pub fn compare_utf8(left: &str, right: &str) -> i32 {
    let a = encoder(left);
    let b = encoder(right);
    let shared = a.len().min(b.len());
    for index in 0..shared {
        if a[index] != b[index] {
            return i32::from(a[index]) - i32::from(b[index]);
        }
    }
    (a.len() as i32) - (b.len() as i32)
}

pub fn trim_space_tab(value: &str) -> &str {
    value.trim_matches(|character| character == ' ' || character == '\t')
}

pub fn has_control_byte(value: &str) -> bool {
    value
        .chars()
        .any(|character| character < '\u{0020}' || character == '\u{007f}')
}

pub fn recognized_value(raw: &str) -> Option<String> {
    if raw.starts_with('|') || raw.starts_with('>') {
        return None;
    }
    let quoted =
        raw.starts_with('\'') || raw.starts_with('"') || raw.ends_with('\'') || raw.ends_with('"');
    if !quoted {
        return Some(raw.to_string());
    }
    if raw.len() >= 2 && raw.as_bytes().first().copied() == raw.as_bytes().last().copied() {
        Some(raw[1..raw.len() - 1].to_string())
    } else {
        None
    }
}

pub fn decode_block_description(lines: &[Option<String>], style: &str) -> String {
    let Some(last_line) = lines.iter().rposition(|line| line.is_some()) else {
        return String::new();
    };
    let mut text = String::new();
    for index in 0..=last_line {
        let line = lines.get(index).and_then(|line| line.as_deref());
        if index > 0 {
            let previous = lines.get(index - 1).and_then(|line| line.as_deref());
            let separator = if style != "|" && previous.is_some() && line.is_some() {
                " "
            } else {
                "\n"
            };
            text.push_str(separator);
        }
        if let Some(line) = line {
            text.push_str(line);
        }
    }
    text.trim().to_string()
}

pub fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && encoder(name).len() <= MAX_NAME_BYTES
        && !has_control_byte(name)
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
}

pub fn parse_skill_metadata(contents: &str, folder_name: &str) -> Option<(String, Option<String>)> {
    let Some(after_opening) = contents.strip_prefix("---") else {
        return valid_skill_name(folder_name).then(|| (folder_name.to_string(), None));
    };
    let opening_len = if after_opening.starts_with("\r\n") {
        5
    } else if after_opening.starts_with('\n') {
        4
    } else if after_opening.is_empty() {
        3
    } else {
        return valid_skill_name(folder_name).then(|| (folder_name.to_string(), None));
    };
    let lines: Vec<&str> = contents[opening_len..].split('\n').collect();
    let closing = lines.iter().enumerate().position(|(index, line)| {
        let line = *line;
        let candidate = if index == lines.len().saturating_sub(1) {
            line
        } else {
            line.strip_suffix('\r').unwrap_or(line)
        };
        candidate == "---"
    })?;
    let through_closing = format!(
        "{}{}",
        &contents[..opening_len],
        lines[..=closing].join("\n")
    );
    let body_bytes = encoder(&through_closing).len() + usize::from(closing + 1 < lines.len());
    if body_bytes > MAX_FRONTMATTER_BYTES {
        return None;
    }
    let header: Vec<&str> = lines[..closing]
        .iter()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut saw_name = false;
    let mut saw_description = false;
    let mut previous_recognized = false;
    let mut index = 0usize;
    while index < header.len() {
        let line = header[index];
        let trimmed = trim_space_tab(line);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            index += 1;
            continue;
        }
        if previous_recognized && (line.starts_with(' ') || line.starts_with('\t')) {
            return None;
        }
        previous_recognized = false;
        let Some(colon) = trimmed.find(':') else {
            index += 1;
            continue;
        };
        let key = trim_space_tab(&trimmed[..colon]);
        let raw = trim_space_tab(&trimmed[colon + 1..]);
        if key == "name" {
            if saw_name {
                return None;
            }
            saw_name = true;
            let value = recognized_value(raw)?;
            name = Some(value);
            previous_recognized = true;
        } else if key == "description" {
            if saw_description {
                return None;
            }
            saw_description = true;
            if BLOCK_DESCRIPTION_STYLES.contains(&raw) {
                let mut block: Vec<Option<String>> = Vec::new();
                let mut base_indent: Option<usize> = None;
                let mut cursor = index;
                while cursor + 1 < header.len() {
                    let next = header[cursor + 1];
                    if trim_space_tab(next).is_empty() {
                        block.push(None);
                        cursor += 1;
                        continue;
                    }
                    let indent = next.bytes().take_while(|byte| *byte == b' ').count();
                    if next.as_bytes().get(indent) == Some(&b'\t') {
                        return None;
                    }
                    if indent == 0 {
                        break;
                    }
                    let base = match base_indent {
                        Some(base) if indent < base => return None,
                        Some(base) => base,
                        None => {
                            base_indent = Some(indent);
                            indent
                        }
                    };
                    let content = &next[base..];
                    if has_control_byte(content) {
                        return None;
                    }
                    block.push(Some(content.to_string()));
                    cursor += 1;
                }
                index = cursor;
                description = Some(decode_block_description(&block, raw));
            } else {
                let value = recognized_value(raw)?;
                if has_control_byte(&value) {
                    return None;
                }
                description = Some(value);
                previous_recognized = true;
            }
        }
        index += 1;
    }
    let name = name?;
    if !valid_skill_name(&name) {
        return None;
    }
    let description = description.filter(|value| !value.is_empty());
    Some((name, description))
}

fn strip_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

fn normalize_path(path: &Path) -> String {
    path.components()
        .collect::<PathBuf>()
        .to_string_lossy()
        .into_owned()
}

fn join_path(base: &str, relative: &str) -> String {
    normalize_path(&Path::new(base).join(relative))
}

fn real_path(target: &str) -> Option<String> {
    fs::canonicalize(target)
        .ok()
        .map(|path| strip_verbatim(&normalize_path(&path)))
}

fn is_link(target: &str) -> bool {
    fs::read_link(target).is_ok()
}

pub fn skill_roots(cwd: &str, home: &str) -> Vec<(String, &'static str, u8, bool)> {
    let mut roots: Vec<(String, &'static str, u8, bool)> = Vec::new();
    let mut current = cwd.to_string();
    while current != home {
        for root in FX_WORKSPACE_ROOTS {
            roots.push((
                join_path(&current, root.relative),
                "project",
                root.rank,
                root.follows_links,
            ));
        }
        let parent = Path::new(&current).parent().map(normalize_path);
        match parent {
            Some(parent) if parent != current => current = parent,
            _ => break,
        }
    }
    for root in FX_HOME_ROOTS {
        roots.push((
            join_path(home, root.relative),
            "user",
            root.rank,
            root.follows_links,
        ));
    }
    roots
}

pub fn skip_unreadable<T>(path: &str, result: std::io::Result<T>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => {
            let _ = path;
            None
        }
    }
}

fn read_prefix(path: &str, limit: u64) -> std::io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn discover_skills_in_root(
    directory: &str,
    scope: &str,
    follows_links: bool,
) -> Vec<(Value, String)> {
    if !follows_links
        && let Some(real) = real_path(directory)
        && real != directory
    {
        return Vec::new();
    }
    let Some(entries) = skip_unreadable(directory, fs::read_dir(directory)) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort_by(|left, right| compare_utf8(left, right).cmp(&0));
    let mut skills: Vec<(Value, String)> = Vec::new();
    for entry in names {
        let entry_path = join_path(directory, &entry);
        if !follows_links && is_link(&entry_path) {
            continue;
        }
        let Ok(entry_info) = fs::metadata(&entry_path) else {
            continue;
        };
        if !entry_info.is_dir() {
            continue;
        }
        let skill_path = join_path(&entry_path, "SKILL.md");
        if !follows_links && is_link(&skill_path) {
            continue;
        }
        let Some(skill_info) = skip_unreadable(&skill_path, fs::metadata(&skill_path)) else {
            continue;
        };
        if !skill_info.is_file() {
            continue;
        }
        let prefix = skip_unreadable(
            &skill_path,
            read_prefix(&skill_path, (MAX_FRONTMATTER_BYTES + 1) as u64),
        );
        let Some(prefix) = prefix else {
            continue;
        };
        let Some((name, description)) = parse_skill_metadata(&decode_skill_file(&prefix), &entry)
        else {
            continue;
        };
        let folder = real_path(&entry_path).unwrap_or_else(|| entry_path.clone());
        let mut skill = Map::new();
        skill.insert("name".to_string(), Value::String(name));
        skill.insert("path".to_string(), Value::String(skill_path));
        skill.insert("scope".to_string(), Value::String(scope.to_string()));
        skill.insert("enabled".to_string(), Value::Bool(true));
        if let Some(description) = description {
            skill.insert("description".to_string(), Value::String(description));
        }
        skills.push((Value::Object(skill), folder));
    }
    skills
}

pub fn discover_fx_skills(cwd: &str, environment: &HashMap<String, String>) -> Vec<Value> {
    let configured_home = environment
        .get("HOME")
        .map(|home| home.trim())
        .filter(|home| !home.is_empty())
        .map(str::to_owned);
    let Some(configured_home) = configured_home else {
        return Vec::new();
    };
    let home = real_path(&configured_home).unwrap_or_else(|| configured_home.clone());
    let cwd = real_path(cwd).unwrap_or_else(|| cwd.to_string());
    let mut seen_folders: HashSet<String> = HashSet::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut found: Vec<(Value, u8)> = Vec::new();
    for (directory, scope, rank, follows_links) in skill_roots(&cwd, &home) {
        for (skill, folder) in discover_skills_in_root(&directory, scope, follows_links) {
            if !seen_folders.insert(folder) {
                continue;
            }
            let Some(name) = skill.get("name").and_then(Value::as_str).map(str::to_owned) else {
                continue;
            };
            if !seen_names.insert(name) {
                continue;
            }
            found.push((skill, rank));
        }
    }
    found.sort_by_key(|(_, rank)| *rank);
    found.into_iter().map(|(skill, _)| skill).collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::*;
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    fn temp_home() -> (TempDir, String) {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let home = strip_verbatim(&normalize_path(&fs::canonicalize(&home).unwrap()));
        (temp, home)
    }

    fn env_home(home: &str) -> HashMap<String, String> {
        HashMap::from([("HOME".to_string(), home.to_string())])
    }

    fn write_skill(root: &str, name: &str) {
        let folder = PathBuf::from(join_path(root, name));
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {name} skill\n---\n\nBody.\n"),
        )
        .unwrap();
    }

    fn write_skill_file(folder: &Path, contents: &[u8]) {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("SKILL.md"), contents).unwrap();
    }

    fn names(skills: &[Value]) -> Vec<String> {
        skills
            .iter()
            .filter_map(|skill| skill.get("name").and_then(Value::as_str).map(str::to_owned))
            .collect()
    }

    #[test]
    fn lists_skills_in_fx_order() {
        let (_temp, home) = temp_home();
        let parent = join_path(&home, "projects");
        let workspace = join_path(&parent, "app");
        write_skill(&join_path(&workspace, ".claude/skills"), "workspace-claude");
        write_skill(&join_path(&workspace, ".fx/skills"), "workspace-fx");
        write_skill(&join_path(&parent, ".agents/skills"), "parent-agents");
        write_skill(&join_path(&parent, "skills"), "parent-shared");
        write_skill(&join_path(&home, ".claude/skills"), "home-claude");
        write_skill(&join_path(&home, ".fx/skills"), "home-fx");
        write_skill(&join_path(&home, "skills"), "home-shared");

        let skills = discover_fx_skills(&workspace, &env_home(&home));

        assert_eq!(
            names(&skills),
            vec![
                "home-fx".to_string(),
                "workspace-fx".to_string(),
                "parent-shared".to_string(),
                "workspace-claude".to_string(),
                "parent-agents".to_string(),
                "home-claude".to_string(),
            ]
        );
    }

    #[test]
    fn offers_the_skill_fx_loads_for_each_name() {
        let (_temp, home) = temp_home();
        let workspace = join_path(&home, "app");
        write_skill_file(
            &PathBuf::from(join_path(&workspace, ".fx/skills/review")),
            b"---\nname: review\n---\nBody.\n",
        );
        write_skill_file(
            &PathBuf::from(join_path(&home, ".claude/skills/review")),
            b"---\nname: Review\n---\n",
        );
        write_skill_file(
            &PathBuf::from(join_path(&home, ".fx/skills/plain")),
            b"No frontmatter.\n",
        );
        write_skill_file(
            &PathBuf::from(join_path(&home, ".fx/skills/unnamed")),
            b"---\ndescription: Missing name\n---\n",
        );
        write_skill_file(
            &PathBuf::from(join_path(&home, ".fx/skills/unclosed")),
            b"---\nname: unclosed\n",
        );
        write_skill_file(
            &PathBuf::from(join_path(&home, ".codex/skills/review")),
            "---\nname: review\u{000b}\n---\n".as_bytes(),
        );
        write_skill_file(
            &PathBuf::from(join_path(&home, ".agents/skills/review")),
            b"---\nname: review\ndescription: first line\n  second line\n---\n",
        );
        let mut bom_file = vec![0xef, 0xbb, 0xbf];
        bom_file.extend_from_slice(
            format!("---\nname: bom-name\n---\n{}", "x".repeat(1_100_000)).as_bytes(),
        );
        write_skill_file(
            &PathBuf::from(join_path(&home, ".fx/skills/bom-folder")),
            &bom_file,
        );
        write_skill_file(
            &PathBuf::from(join_path(&home, ".fx/skills/replacement")),
            "---\nname: replacement\ndescription: Replace \u{fffd} in imported text.\n---\n"
                .as_bytes(),
        );
        let mut bad_bytes = b"---\nname: bad".to_vec();
        bad_bytes.extend_from_slice(&[0xff, 0x0a, 0x2d, 0x2d, 0x2d, 0x0a]);
        write_skill_file(
            &PathBuf::from(join_path(&home, ".fx/skills/bad-bytes")),
            &bad_bytes,
        );
        write_skill_file(
            &PathBuf::from(join_path(&home, ".fx/skills/accent-upper")),
            "---\nname: \u{00c9}t\u{00e9}\n---\n".as_bytes(),
        );
        write_skill_file(
            &PathBuf::from(join_path(&home, ".fx/skills/accent-lower")),
            "---\nname: \u{00e9}t\u{00e9}\n---\n".as_bytes(),
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            write_skill_file(
                &PathBuf::from(join_path(&home, "library/linked")),
                b"---\nname: linked\n---\n",
            );
            symlink(
                PathBuf::from(join_path(&home, "library/linked")),
                PathBuf::from(join_path(&home, ".fx/skills/linked")),
            )
            .unwrap();
            fs::create_dir_all(PathBuf::from(join_path(&home, ".fx/skills/linked-file"))).unwrap();
            symlink(
                PathBuf::from(join_path(&home, "library/linked/SKILL.md")),
                PathBuf::from(join_path(&home, ".fx/skills/linked-file/SKILL.md")),
            )
            .unwrap();
        }

        let skills = discover_fx_skills(&workspace, &env_home(&home));

        let actual: Vec<(String, String)> = skills
            .iter()
            .map(|skill| {
                (
                    skill
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap()
                        .to_string(),
                    skill
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap()
                        .to_string(),
                )
            })
            .collect();
        assert_eq!(
            actual,
            vec![
                (
                    "été".to_string(),
                    join_path(&home, ".fx/skills/accent-lower/SKILL.md"),
                ),
                (
                    "Été".to_string(),
                    join_path(&home, ".fx/skills/accent-upper/SKILL.md"),
                ),
                (
                    "bom-folder".to_string(),
                    join_path(&home, ".fx/skills/bom-folder/SKILL.md"),
                ),
                (
                    "plain".to_string(),
                    join_path(&home, ".fx/skills/plain/SKILL.md"),
                ),
                (
                    "replacement".to_string(),
                    join_path(&home, ".fx/skills/replacement/SKILL.md"),
                ),
                (
                    "review".to_string(),
                    join_path(&workspace, ".fx/skills/review/SKILL.md"),
                ),
                (
                    "Review".to_string(),
                    join_path(&home, ".claude/skills/review/SKILL.md"),
                ),
            ]
        );
    }

    #[test]
    #[cfg(unix)]
    fn lists_nothing_from_a_linked_managed_root() {
        use std::os::unix::fs::symlink;

        let (_temp, home) = temp_home();
        write_skill_file(
            &PathBuf::from(join_path(&home, "dotfiles/fx-skills/managed")),
            b"---\nname: managed\n---\n",
        );
        write_skill_file(
            &PathBuf::from(join_path(&home, ".claude/skills/compat")),
            b"---\nname: compat\n---\n",
        );
        fs::create_dir_all(PathBuf::from(join_path(&home, ".fx"))).unwrap();
        symlink(
            PathBuf::from(join_path(&home, "dotfiles/fx-skills")),
            PathBuf::from(join_path(&home, ".fx/skills")),
        )
        .unwrap();

        let skills = discover_fx_skills(&join_path(&home, "app"), &env_home(&home));

        assert_eq!(names(&skills), vec!["compat".to_string()]);
    }
}
