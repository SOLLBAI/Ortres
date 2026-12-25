#![allow(dead_code)]
//! Port of apps/server/src/agentAssets/SkillLibrary.ts 350 lines
//! Declarations: LibrarySkill, SkillSyncOutcome, librarySkillsDirectory, slugOf, exactSkillName, slugifySkillName, skillSlug, parseSkillFrontmatter, readFileOrNull, readLibrarySkill, listLibrarySkills, isPathInside, importLibrarySkill, removeLibrarySkill, pointsIntoLibrary, copySkillTree, linkTargetsSource, syncSkillsToDirectory

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ortres_shared::js_text::js_trim;

use crate::antigravity_auth_support::rule_copies_json::{LinkType, create_link};
use crate::provider::drivers::claude_skills::{YamlValue, parse_yaml_document_top};
use crate::shared_file_turn::StillHeld;

pub const LIBRARY_DIRECTORY_NAME: &str = "library";
pub const LIBRARY_SKILLS_DIRECTORY_NAME: &str = "skills";
pub const SKILL_FILE_NAME: &str = "SKILL.md";

#[derive(Debug, Clone)]
pub struct LibrarySkill {
    pub name: String,
    pub description: Option<String>,
    pub directory: String,
}

#[derive(Debug, Clone)]
pub struct SkillSyncOutcome {
    pub linked: Vec<String>,
    pub unchanged: Vec<String>,
    pub removed: Vec<String>,
    pub skipped: Vec<SkippedSkill>,
}

#[derive(Debug, Clone)]
pub struct SkippedSkill {
    pub name: String,
    pub reason: String,
}

pub fn library_skills_directory(base_directory: &str) -> PathBuf {
    Path::new(base_directory)
        .join(LIBRARY_DIRECTORY_NAME)
        .join(LIBRARY_SKILLS_DIRECTORY_NAME)
}

fn slug_of(value: &str) -> String {
    let mut slug = String::new();
    let mut in_run = false;
    for character in js_trim(value).to_lowercase().chars() {
        // A run of other characters becomes one `-`; a `-` already there stays.
        let kept = character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-');
        if kept {
            slug.push(character);
        } else if !in_run {
            slug.push('-');
        }
        in_run = !kept;
    }
    slug.trim_matches(['-', '.']).to_string()
}

fn exact_skill_name(value: &str) -> Result<String, String> {
    let name = value.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(format!("Invalid skill folder name: {value}"));
    }
    Ok(name.to_string())
}

pub fn slugify_skill_name(value: &str) -> String {
    let slug = slug_of(value);
    if slug.is_empty() {
        "skill".to_string()
    } else {
        slug
    }
}

fn skill_slug(candidates: &[String]) -> String {
    for candidate in candidates {
        let slug = slug_of(candidate);
        if !slug.is_empty() {
            return slug;
        }
    }
    // Hash first candidate with sha256, take first 8 hex chars
    use sha2::{Digest, Sha256};
    let first = candidates.first().map(|s| s.as_str()).unwrap_or("");
    let mut hasher = Sha256::new();
    hasher.update(first.as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    format!("skill-{}", &hex[..8])
}

#[derive(Debug, Clone, Default)]
pub struct Frontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
}

pub fn parse_skill_frontmatter(contents: &str) -> Frontmatter {
    // FRONTMATTER_PATTERN = /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    static FRONTMATTER: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| {
            regex::Regex::new(r"(?s)^---\r?\n(.*?)\r?\n---(?:\r?\n|$)").ok()
        });
    let Some(yaml) = FRONTMATTER
        .as_ref()
        .and_then(|pattern| pattern.captures(contents))
        .and_then(|captures| captures.get(1))
    else {
        return Frontmatter::default();
    };
    let Ok(YamlValue::Mapping(record)) = parse_yaml_document_top(yaml.as_str()) else {
        return Frontmatter::default();
    };
    let field = |key: &str| match record.get(key) {
        Some(YamlValue::String(value)) if !js_trim(value).is_empty() => Some(value.clone()),
        _ => None,
    };
    Frontmatter {
        name: field("name"),
        description: field("description"),
    }
}

async fn read_file_or_null(path: &str) -> Option<String> {
    tokio::fs::read_to_string(path).await.ok()
}

async fn read_library_skill(directory: &str) -> Option<LibrarySkill> {
    let contents =
        read_file_or_null(&Path::new(directory).join(SKILL_FILE_NAME).to_string_lossy()).await?;
    let frontmatter = parse_skill_frontmatter(&contents);
    Some(LibrarySkill {
        name: Path::new(directory)
            .file_name()?
            .to_string_lossy()
            .to_string(),
        description: frontmatter
            .description
            .map(|d| js_trim(&d).to_string())
            .filter(|s| !s.is_empty()),
        directory: directory.to_string(),
    })
}

pub async fn list_library_skills(base_directory: &str) -> Vec<LibrarySkill> {
    let root = library_skills_directory(base_directory);
    let mut entries = match tokio::fs::read_dir(&root).await {
        Ok(e) => e,
        Err(_) => return vec![],
    };
    let mut skills = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        if !entry
            .file_type()
            .await
            .map(|ft| ft.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        let dir = entry.path().to_string_lossy().to_string();
        if let Some(skill) = read_library_skill(&dir).await {
            skills.push(skill);
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

pub fn is_path_inside(root: &str, path: &str) -> bool {
    let root_path = Path::new(root);
    let path_path = Path::new(path);
    match path_path.strip_prefix(root_path) {
        Ok(relative) => {
            let rel_str = relative.to_string_lossy().to_string();
            !rel_str.is_empty() && !rel_str.starts_with("..") && !relative.is_absolute()
        }
        Err(_) => false,
    }
}

pub struct ImportInput {
    pub base_directory: String,
    pub source_directory: String,
    pub name: Option<String>,
    pub force: Option<bool>,
    pub exact_name: Option<bool>,
    /// Asked once the copy is made, before it replaces anything.
    pub still_held: StillHeld,
}

/// An edit whose turn at the library ran out stops here, with what it did so far left as it is.
pub const TURN_LOST: &str = "The app library changed meanwhile. Refresh and try again.";

pub async fn import_library_skill(input: ImportInput) -> Result<LibrarySkill, String> {
    let contents = read_file_or_null(
        &Path::new(&input.source_directory)
            .join(SKILL_FILE_NAME)
            .to_string_lossy(),
    )
    .await;
    let contents = match contents {
        Some(c) => c,
        None => {
            return Err(format!(
                "No {} in {}",
                SKILL_FILE_NAME, input.source_directory
            ));
        }
    };
    let frontmatter = parse_skill_frontmatter(&contents);
    let name = if input.exact_name == Some(true) {
        exact_skill_name(
            &input
                .name
                .clone()
                .or_else(|| frontmatter.name.clone())
                .unwrap_or_else(|| {
                    Path::new(&input.source_directory)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default()
                }),
        )
        .map_err(|e| e.to_string())?
    } else {
        let mut candidates = Vec::new();
        if let Some(n) = input.name {
            candidates.push(n);
        }
        if let Some(n) = frontmatter.name {
            candidates.push(n);
        }
        candidates.push(
            Path::new(&input.source_directory)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
        );
        skill_slug(&candidates)
    };

    let destination = library_skills_directory(&input.base_directory).join(&name);
    if input.force != Some(true)
        && read_file_or_null(&destination.join(SKILL_FILE_NAME).to_string_lossy())
            .await
            .is_some()
    {
        return Err(format!(
            "Skill {name} already exists. Replace it or remove it first."
        ));
    }

    // Copy beside the skills folder, then swap in, so a failed import leaves nothing behind and a forced import from the destination itself still has its source while copying.
    let staging = Path::new(&input.base_directory)
        .join(LIBRARY_DIRECTORY_NAME)
        .join(format!(".import-{}", uuid::Uuid::new_v4()));
    let result: Result<LibrarySkill, String> = async {
        let source_root = tokio::fs::canonicalize(&input.source_directory)
            .await
            .unwrap_or_else(|_| {
                PathBuf::from(&input.source_directory)
                    .join("")
                    .canonicalize()
                    .unwrap_or_else(|_| PathBuf::from(&input.source_directory))
            });
        let mut directories_on_path = HashSet::new();
        copy_skill_tree(
            &input.source_directory,
            &staging.to_string_lossy(),
            &source_root.to_string_lossy(),
            &mut directories_on_path,
        )
        .await?;
        if !(input.still_held)() {
            return Err(TURN_LOST.to_owned());
        }
        let _ = tokio::fs::remove_dir_all(&destination).await;
        if let Some(parent) = destination.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        tokio::fs::rename(&staging, &destination)
            .await
            .map_err(|e| e.to_string())?;
        Ok(LibrarySkill {
            name: name.clone(),
            description: frontmatter
                .description
                .map(|d| js_trim(&d).to_string())
                .filter(|s| !s.is_empty()),
            directory: destination.to_string_lossy().to_string(),
        })
    }
    .await;

    let _ = tokio::fs::remove_dir_all(&staging).await;
    result
}

pub async fn remove_library_skill(
    base_directory: &str,
    name: &str,
    exact_name: Option<bool>,
) -> Result<bool, String> {
    let dir_name = if exact_name == Some(true) {
        exact_skill_name(name)?
    } else {
        slugify_skill_name(name)
    };
    let directory = library_skills_directory(base_directory).join(dir_name);
    let skill = read_library_skill(&directory.to_string_lossy()).await;
    if skill.is_none() {
        return Ok(false);
    }
    tokio::fs::remove_dir_all(&directory)
        .await
        .map_err(|e| e.to_string())?;
    Ok(true)
}

async fn points_into_library(link_path: &str, library_real: &str) -> bool {
    let target = match tokio::fs::read_link(link_path).await {
        Ok(t) => t,
        Err(_) => return false,
    };
    let resolved = Path::new(link_path)
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(target);
    // A link whose skill is gone still counts, through the folder it names.
    if let Ok(real) = tokio::fs::canonicalize(&resolved).await
        && is_path_inside(library_real, &real.to_string_lossy())
    {
        return true;
    }
    let parent = resolved.parent().unwrap_or_else(|| Path::new(""));
    parent.file_name().map(|n| n.to_string_lossy().to_string())
        == Some(LIBRARY_SKILLS_DIRECTORY_NAME.to_string())
        && parent
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            == Some(LIBRARY_DIRECTORY_NAME.to_string())
}

async fn copy_skill_tree(
    source: &str,
    destination: &str,
    source_root: &str,
    directories_on_path: &mut HashSet<String>,
) -> Result<(), String> {
    let metadata = tokio::fs::symlink_metadata(source)
        .await
        .map_err(|e| e.to_string())?;
    if metadata.is_symlink() {
        let resolved = tokio::fs::canonicalize(source).await.ok();
        if let Some(resolved_path) = resolved {
            let resolved_str = resolved_path.to_string_lossy().to_string();
            if resolved_str != source_root && !is_path_inside(source_root, &resolved_str) {
                return Ok(());
            }
            return Box::pin(copy_skill_tree(
                &resolved_str,
                destination,
                source_root,
                directories_on_path,
            ))
            .await;
        }
        return Ok(());
    }
    if metadata.is_dir() {
        let real = tokio::fs::canonicalize(source)
            .await
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| source.to_string());
        if directories_on_path.contains(&real) {
            return Ok(());
        }
        directories_on_path.insert(real.clone());
        let result = async {
            tokio::fs::create_dir_all(destination)
                .await
                .map_err(|e| e.to_string())?;
            let mut entries = tokio::fs::read_dir(source)
                .await
                .map_err(|e| e.to_string())?;
            while let Ok(Some(entry)) = entries.next_entry().await {
                let entry_path = entry.path();
                let dest_path = Path::new(destination).join(entry.file_name());
                Box::pin(copy_skill_tree(
                    &entry_path.to_string_lossy(),
                    &dest_path.to_string_lossy(),
                    source_root,
                    directories_on_path,
                ))
                .await?;
            }
            Ok::<(), String>(())
        }
        .await;
        directories_on_path.remove(&real);
        return result;
    }
    if metadata.is_file() {
        tokio::fs::copy(source, destination)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

async fn link_targets_source(link_path: &str, source_directory: &str) -> bool {
    let target = match tokio::fs::read_link(link_path).await {
        Ok(t) => t,
        Err(_) => return false,
    };
    let resolved = Path::new(link_path)
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(target);
    let link_real = tokio::fs::canonicalize(&resolved).await.unwrap_or(resolved);
    let source_real = tokio::fs::canonicalize(source_directory)
        .await
        .unwrap_or_else(|_| PathBuf::from(source_directory));
    link_real == source_real
}

/// A junction on Windows, where a symlink needs a privilege.
async fn link_skill(source_directory: &str, target: &str) {
    let (source, target) = (source_directory.to_string(), target.to_string());
    let _ = tokio::task::spawn_blocking(move || create_link(&target, &source, LinkType::Junction))
        .await;
}

pub async fn sync_skills_to_directory(
    base_directory: &str,
    target_directory: &str,
) -> SkillSyncOutcome {
    let library_directory = library_skills_directory(base_directory);
    let _ = tokio::fs::create_dir_all(target_directory).await;
    let library_real = tokio::fs::canonicalize(&library_directory)
        .await
        .unwrap_or_else(|_| library_directory.clone())
        .to_string_lossy()
        .to_string();
    let skills = list_library_skills(base_directory).await;

    let mut linked = Vec::new();
    let mut unchanged = Vec::new();
    let mut removed = Vec::new();
    let mut skipped = Vec::new();

    for skill in &skills {
        let target = Path::new(target_directory).join(&skill.name);
        let target_str = target.to_string_lossy().to_string();
        let Ok(stats) = tokio::fs::symlink_metadata(&target).await else {
            link_skill(&skill.directory, &target_str).await;
            linked.push(skill.name.clone());
            continue;
        };
        if !stats.is_symlink() {
            skipped.push(SkippedSkill {
                name: skill.name.clone(),
                reason: "a real directory already exists".to_string(),
            });
            continue;
        }
        if link_targets_source(&target_str, &skill.directory).await {
            unchanged.push(skill.name.clone());
            continue;
        }
        if !points_into_library(&target_str, &library_real).await {
            skipped.push(SkippedSkill {
                name: skill.name.clone(),
                reason: "a link to another directory already exists".to_string(),
            });
            continue;
        }
        if tokio::fs::remove_file(&target).await.is_err() {
            let _ = tokio::fs::remove_dir_all(&target).await;
        }
        link_skill(&skill.directory, &target_str).await;
        linked.push(skill.name.clone());
    }

    let mut target_entries = match tokio::fs::read_dir(target_directory).await {
        Ok(e) => e,
        Err(_) => {
            return SkillSyncOutcome {
                linked,
                unchanged,
                removed,
                skipped,
            };
        }
    };
    let library_names: HashSet<String> = skills.iter().map(|s| s.name.clone()).collect();
    while let Ok(Some(entry)) = target_entries.next_entry().await {
        if library_names.contains(&entry.file_name().to_string_lossy().to_string()) {
            continue;
        }
        let target = entry.path();
        let target_str = target.to_string_lossy().to_string();
        if !tokio::fs::symlink_metadata(&target)
            .await
            .map(|m| m.is_symlink())
            .unwrap_or(false)
        {
            continue;
        }
        if !points_into_library(&target_str, &library_real).await {
            continue;
        }
        if tokio::fs::remove_file(&target).await.is_err() {
            let _ = tokio::fs::remove_dir_all(&target).await;
        }
        removed.push(entry.file_name().to_string_lossy().to_string());
    }

    SkillSyncOutcome {
        linked,
        unchanged,
        removed,
        skipped,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn library_skills_directory_joins() {
        let dir = library_skills_directory("/base");
        assert!(dir.to_string_lossy().contains("library"));
        assert!(dir.to_string_lossy().contains("skills"));
    }

    #[test]
    fn slug_of_cases() {
        assert_eq!(slug_of("My Skill"), "my-skill");
        assert_eq!(slug_of("  --My--Skill--  "), "my--skill");
        assert_eq!(slug_of("One - Two"), "one---two");
        assert_eq!(slug_of(""), "");
        assert_eq!(slug_of("CJK 技能"), "cjk");
    }

    #[test]
    fn exact_skill_name_validates() {
        assert!(exact_skill_name("valid-name").is_ok());
        assert!(exact_skill_name("").is_err());
        assert!(exact_skill_name(".").is_err());
        assert!(exact_skill_name("..").is_err());
        assert!(exact_skill_name("a/b").is_err());
        assert!(exact_skill_name("a\\b").is_err());
    }

    #[test]
    fn slugify_skill_name_fallbacks_to_skill() {
        assert_eq!(slugify_skill_name(""), "skill");
        assert_eq!(slugify_skill_name("My Skill"), "my-skill");
    }

    #[test]
    fn skill_slug_first_readable_or_hash() {
        assert_eq!(skill_slug(&["".to_string(), "Valid".to_string()]), "valid");
        let hash_slug = skill_slug(&["".to_string(), "   ".to_string()]);
        assert!(hash_slug.starts_with("skill-"));
        assert_eq!(hash_slug.len(), 14); // skill- + 8 hex
    }

    #[test]
    fn parse_skill_frontmatter_valid_and_invalid() {
        let content = "---\nname: My Skill\ndescription: A description\n---\n# Content";
        let front = parse_skill_frontmatter(content);
        assert_eq!(front.name, Some("My Skill".to_string()));
        assert_eq!(front.description, Some("A description".to_string()));

        let content_no_front = "# No frontmatter";
        let front2 = parse_skill_frontmatter(content_no_front);
        assert!(front2.name.is_none());

        let content_empty = "---\n---\n";
        let front3 = parse_skill_frontmatter(content_empty);
        assert!(front3.name.is_none());

        let content_with_bom = "\u{feff}---\nname: Bom Skill\n---\n".to_string();
        let front4 = parse_skill_frontmatter(&content_with_bom);
        assert_eq!(front4.name, Some("Bom Skill".to_string()));
    }

    // TS: "reads frontmatter as YAML: a BOM, quotes with #, and block scalars"
    #[test]
    fn reads_frontmatter_as_yaml() {
        let front = parse_skill_frontmatter(
            "\u{feff}---\nname: \"Fix issue #12\"\ndescription: >\n  Folded\n  text\n---\n",
        );
        assert_eq!(front.name.as_deref(), Some("Fix issue #12"));
        assert_eq!(front.description.as_deref(), Some("Folded text\n"));
        let broken = parse_skill_frontmatter("---\nname: [unclosed\n---\n");
        assert_eq!((broken.name, broken.description), (None, None));
    }

    #[test]
    fn takes_only_top_level_strings_from_the_frontmatter() {
        let front = parse_skill_frontmatter(
            "---\nmetadata:\n  name: Nested\ndescription: >-\n  Two\n  lines\nname: 12\n---\n",
        );
        assert_eq!(front.name, None);
        assert_eq!(front.description.as_deref(), Some("Two lines"));
    }

    #[test]
    fn is_path_inside_checks() {
        assert!(is_path_inside("/a/b", "/a/b/c"));
        assert!(!is_path_inside("/a/b", "/a/b"));
        assert!(!is_path_inside("/a/b", "/a"));
        assert!(!is_path_inside("/a/b", "/a/b/../c"));
        assert!(is_path_inside("/a", "/a/b"));
    }

    #[test]
    fn constants_match_ts() {
        assert_eq!(LIBRARY_DIRECTORY_NAME, "library");
        assert_eq!(LIBRARY_SKILLS_DIRECTORY_NAME, "skills");
        assert_eq!(SKILL_FILE_NAME, "SKILL.md");
    }
}
