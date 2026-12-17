use std::collections::HashSet;

pub const PROJECT_TRACKED_FOLDERS_MAX: usize = 128;

/// TS `ProjectTrackedFolder`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectTrackedFolder {
    pub path: String,
    pub name: String,
    pub discovered: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceScannedFolderSource {
    Child,
    CodeWorkspace,
}

/// TS `WorkspaceScannedFolder`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceScannedFolder {
    pub path: String,
    pub name: String,
    pub is_git_repository: bool, // isGitRepository
    pub source: WorkspaceScannedFolderSource,
}

fn is_js_whitespace(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

/// JavaScript `String.prototype.slice(0, 128)` measured in UTF-16 code units. A surrogate pair
/// split by the limit is dropped (Node keeps a lone high surrogate, which a Rust `String` cannot).
fn slice_utf16_128(value: &str) -> String {
    let mut units = 0usize;
    let mut result = String::new();
    for c in value.chars() {
        let width = c.len_utf16();
        if units + width > 128 {
            break;
        }
        units += width;
        result.push(c);
    }
    result
}

/// Folders a project's `.code-workspace` file lists that the project does not cover yet. The
/// server finds repositories inside the project folder itself; a listed folder outside it is only
/// offered, since adding it lets agents work somewhere new.
pub fn suggested_tracked_folders(
    tracked: &[ProjectTrackedFolder],
    scanned: &[WorkspaceScannedFolder],
) -> Vec<ProjectTrackedFolder> {
    let mut seen: HashSet<&str> = tracked.iter().map(|folder| folder.path.as_str()).collect();
    let mut suggested = Vec::new();
    for folder in scanned {
        if folder.source != WorkspaceScannedFolderSource::CodeWorkspace
            || seen.contains(folder.path.as_str())
        {
            continue;
        }
        seen.insert(folder.path.as_str());
        // The project schema caps a name's length.
        let trimmed = slice_utf16_128(&folder.name)
            .trim_matches(is_js_whitespace)
            .to_owned();
        let name = if trimmed.is_empty() {
            folder.path.clone()
        } else {
            trimmed
        };
        suggested.push(ProjectTrackedFolder {
            path: folder.path.clone(),
            name,
            discovered: None,
        });
    }
    suggested
}

/// The list to send as a project's `trackedFolders` after adding folders. Tracked folders keep
/// their place and name; `None` means the result would pass the server's limit.
pub fn append_tracked_folders(
    tracked: &[ProjectTrackedFolder],
    added: &[ProjectTrackedFolder],
) -> Option<Vec<ProjectTrackedFolder>> {
    let mut seen: HashSet<&str> = tracked.iter().map(|folder| folder.path.as_str()).collect();
    let mut next: Vec<ProjectTrackedFolder> = tracked.to_vec();
    for folder in added {
        if seen.contains(folder.path.as_str()) {
            continue;
        }
        seen.insert(folder.path.as_str());
        next.push(folder.clone());
    }
    (next.len() <= PROJECT_TRACKED_FOLDERS_MAX).then_some(next)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn listed(name: &str, path: &str) -> WorkspaceScannedFolder {
        WorkspaceScannedFolder {
            path: path.to_owned(),
            name: name.to_owned(),
            is_git_repository: true,
            source: WorkspaceScannedFolderSource::CodeWorkspace,
        }
    }

    fn child(name: &str) -> WorkspaceScannedFolder {
        WorkspaceScannedFolder {
            path: format!("/work/{name}"),
            name: name.to_owned(),
            is_git_repository: true,
            source: WorkspaceScannedFolderSource::Child,
        }
    }

    fn listed_default(name: &str) -> WorkspaceScannedFolder {
        listed(name, &format!("/work/{name}"))
    }

    fn tracked(path: &str, name: &str) -> ProjectTrackedFolder {
        ProjectTrackedFolder {
            path: path.to_owned(),
            name: name.to_owned(),
            discovered: None,
        }
    }

    #[test]
    fn offers_workspace_listed_folders_once_and_skips_tracked_or_child_folders() {
        let existing = [ProjectTrackedFolder {
            path: "/work/api".to_owned(),
            name: "API".to_owned(),
            discovered: Some(true),
        }];
        let long_name = "x".repeat(200);
        let result = suggested_tracked_folders(
            &existing,
            &[
                listed_default("api"),
                listed_default("lib"),
                listed_default("lib"),
                child("web"),
                listed_default(&long_name),
            ],
        );
        assert_eq!(
            result,
            vec![
                tracked("/work/lib", "lib"),
                tracked(&format!("/work/{long_name}"), &"x".repeat(128)),
            ]
        );
    }

    #[test]
    fn trims_names_after_the_utf16_cut_and_falls_back_to_the_path() {
        assert_eq!(
            suggested_tracked_folders(&[], &[listed("  ", " /w/blank")]),
            vec![tracked(" /w/blank", " /w/blank")]
        );
        let e_acute = "é".repeat(130);
        assert_eq!(
            suggested_tracked_folders(&[], &[listed_default(&e_acute)]),
            vec![tracked(&format!("/work/{e_acute}"), &"é".repeat(128))]
        );
        assert_eq!(
            suggested_tracked_folders(&[], &[listed_default(" padded name  ")]),
            vec![tracked("/work/ padded name  ", "padded name")]
        );
        let name = format!("{}  b", "a".repeat(127));
        assert_eq!(
            suggested_tracked_folders(&[], &[listed(&name, "/w/sp")]),
            vec![tracked("/w/sp", &"a".repeat(127))]
        );
    }

    #[test]
    fn drops_an_emoji_split_by_the_utf16_limit() {
        // Node keeps the lone high surrogate (127 `a`s + `\u{d83d}`); a Rust String drops the
        // whole code point, which is the documented divergence.
        let name = format!("{}😀", "a".repeat(127));
        assert_eq!(
            suggested_tracked_folders(&[], &[listed(&name, "/w/emoji")]),
            vec![tracked("/w/emoji", &"a".repeat(127))]
        );
    }

    #[test]
    fn appends_new_folders_after_the_tracked_ones_and_skips_duplicates() {
        let existing = [
            tracked("/elsewhere/tools", "tools"),
            tracked("/work/api", "API"),
        ];
        let added = [tracked("/work/api", "api"), tracked("/work/web", "web")];
        assert_eq!(
            append_tracked_folders(&existing, &added),
            Some(vec![
                tracked("/elsewhere/tools", "tools"),
                tracked("/work/api", "API"),
                tracked("/work/web", "web"),
            ])
        );
    }

    #[test]
    fn refuses_a_list_longer_than_the_server_accepts() {
        let existing: Vec<ProjectTrackedFolder> = (0..PROJECT_TRACKED_FOLDERS_MAX)
            .map(|index| tracked(&format!("/work/{index}"), &index.to_string()))
            .collect();
        assert_eq!(
            append_tracked_folders(&existing, &[tracked("/work/0", "0")]),
            Some(existing.clone())
        );
        assert_eq!(
            append_tracked_folders(&existing, &[tracked("/work/extra", "extra")]),
            None
        );
    }
}
