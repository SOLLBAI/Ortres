#![allow(dead_code)]
//! Editor extension binary location and update candidates, ported from
//! `packages/provider-acp-registry/src/server/extensionBinary.ts`.

use std::cmp::Ordering;

/// `EXTENSION_FOLDER` regex, matched by hand (ASCII, case-insensitive):
/// `^([a-z0-9][\w-]*\.[a-z0-9][\w-]*?)-(\d+(?:\.\d+)*)(-[a-z0-9_-]+)?$` with `i`.
fn is_word_dash(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn is_alnum(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
}

/// Returns `(extensionId, version, platform)` where `platform` keeps the regex group's leading
/// `-` (or is empty).
fn match_extension_folder(folder: &str) -> Option<(String, String, String)> {
    let bytes = folder.as_bytes();
    if bytes.is_empty() || bytes.iter().any(|byte| !byte.is_ascii()) {
        return None;
    }
    let dot = bytes.iter().position(|byte| *byte == b'.')?;
    if dot == 0 || !is_alnum(bytes[0]) || !bytes[..dot].iter().all(|byte| is_word_dash(*byte)) {
        return None;
    }
    if bytes.get(dot + 1).is_none_or(|byte| !is_alnum(*byte)) {
        return None;
    }
    for hyphen in (dot + 2)..bytes.len() {
        if bytes[hyphen] != b'-' {
            continue;
        }
        if !bytes[dot + 1..hyphen]
            .iter()
            .all(|byte| is_word_dash(*byte))
        {
            return None;
        }
        let start = hyphen + 1;
        if bytes.get(start).is_none_or(|byte| !byte.is_ascii_digit()) {
            continue;
        }
        let mut position = start;
        while position < bytes.len() && bytes[position].is_ascii_digit() {
            position += 1;
        }
        loop {
            if bytes.get(position) == Some(&b'.')
                && bytes
                    .get(position + 1)
                    .is_some_and(|byte| byte.is_ascii_digit())
            {
                position += 1;
                while position < bytes.len() && bytes[position].is_ascii_digit() {
                    position += 1;
                }
            } else {
                break;
            }
        }
        let version = folder.get(start..position)?.to_owned();
        if position == bytes.len() {
            return Some((folder[..hyphen].to_owned(), version, String::new()));
        }
        if bytes[position] == b'-'
            && position + 1 < bytes.len()
            && bytes[position + 1..].iter().all(|byte| is_word_dash(*byte))
        {
            return Some((
                folder[..hyphen].to_owned(),
                version,
                folder[position..].to_owned(),
            ));
        }
    }
    None
}

/// `compareVersions`.
pub fn compare_versions(a: &str, b: &str) -> i64 {
    let left: Vec<i64> = a
        .split('.')
        .map(|part| part.parse::<i64>().unwrap_or(0))
        .collect();
    let right: Vec<i64> = b
        .split('.')
        .map(|part| part.parse::<i64>().unwrap_or(0))
        .collect();
    let length = left.len().max(right.len());
    for index in 0..length {
        let difference =
            left.get(index).copied().unwrap_or(0) - right.get(index).copied().unwrap_or(0);
        if difference != 0 {
            return difference;
        }
    }
    0
}

/// `extensionLocation`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExtensionLocation {
    separator: String,
    extensions_directory: String,
    extension_id: String,
    version: String,
    platform: String,
    rest: Vec<String>,
}

fn extension_location(command: &str) -> Option<ExtensionLocation> {
    let separator = if command.contains('\\') { "\\" } else { "/" };
    let segments: Vec<&str> = command.split(['\\', '/']).collect();
    let mut folder_index: Option<usize> = None;
    for index in 1..segments.len() {
        let previous = segments[index - 1];
        let segment = segments[index];
        if previous.eq_ignore_ascii_case("extensions") && match_extension_folder(segment).is_some()
        {
            folder_index = Some(index);
            break;
        }
    }
    let folder_index = folder_index?;
    if folder_index + 1 >= segments.len() {
        return None;
    }
    let (extension_id, version, platform) = match_extension_folder(segments[folder_index])?;
    Some(ExtensionLocation {
        separator: separator.to_owned(),
        extensions_directory: segments[..folder_index].join(separator),
        extension_id,
        version,
        platform,
        rest: segments[folder_index + 1..]
            .iter()
            .map(|segment| (*segment).to_owned())
            .collect(),
    })
}

/// `updatedExtensionBinaryCandidates`.
pub fn updated_extension_binary_candidates<F>(command: &str, mut read_folders: F) -> Vec<String>
where
    F: FnMut(&str) -> Vec<String>,
{
    let Some(location) = extension_location(command) else {
        return Vec::new();
    };
    let mut candidates: Vec<(String, String)> = Vec::new();
    for folder in read_folders(&location.extensions_directory) {
        let Some((id, candidate_version, candidate_platform)) = match_extension_folder(&folder)
        else {
            continue;
        };
        if id.eq_ignore_ascii_case(&location.extension_id)
            && candidate_platform.eq_ignore_ascii_case(&location.platform)
            && candidate_version != location.version
        {
            candidates.push((folder, candidate_version));
        }
    }
    candidates.sort_by(|left, right| match compare_versions(&right.1, &left.1) {
        difference if difference < 0 => Ordering::Less,
        difference if difference > 0 => Ordering::Greater,
        _ => Ordering::Equal,
    });
    candidates
        .into_iter()
        .map(|(folder, _)| {
            let mut parts = vec![location.extensions_directory.clone(), folder];
            parts.extend(location.rest.iter().cloned());
            parts.join(&location.separator)
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn finds_the_binary_in_newer_versions_of_the_same_extension_newest_first() {
        let saved = "C:\\Users\\me\\.vscode\\extensions\\kilocode.kilo-code-7.8.40-win32-x64\\bin\\kilo.exe";
        let folders = vec![
            "kilocode.kilo-code-7.9.0-win32-x64".to_owned(),
            "kilocode.kilo-code-7.10.1-win32-x64".to_owned(),
            "kilocode.kilo-code-7.11.0-darwin-arm64".to_owned(),
            "kilocode.kilo-code-extra-8.0.0-win32-x64".to_owned(),
            "ms-python.python-2026.1.0".to_owned(),
        ];
        assert_eq!(
            updated_extension_binary_candidates(saved, |_| folders.clone()),
            vec![
                "C:\\Users\\me\\.vscode\\extensions\\kilocode.kilo-code-7.10.1-win32-x64\\bin\\kilo.exe",
                "C:\\Users\\me\\.vscode\\extensions\\kilocode.kilo-code-7.9.0-win32-x64\\bin\\kilo.exe",
            ]
        );
    }

    #[test]
    fn handles_posix_paths_and_extensions_without_a_platform_suffix() {
        let mut seen_directory: Option<String> = None;
        let candidates = updated_extension_binary_candidates(
            "/home/me/.cursor/extensions/kilocode.kilo-code-7.8.40/bin/kilo",
            |directory| {
                seen_directory = Some(directory.to_owned());
                vec![
                    "kilocode.kilo-code-7.9.0".to_owned(),
                    "kilocode.kilo-code-7.9.0-linux-x64".to_owned(),
                ]
            },
        );
        assert_eq!(
            seen_directory.as_deref(),
            Some("/home/me/.cursor/extensions")
        );
        assert_eq!(
            candidates,
            vec!["/home/me/.cursor/extensions/kilocode.kilo-code-7.9.0/bin/kilo"]
        );
    }

    #[test]
    fn leaves_commands_outside_an_extension_folder_alone() {
        let read = |_: &str| vec!["kilocode.kilo-code-7.9.0-win32-x64".to_owned()];
        assert_eq!(
            updated_extension_binary_candidates("C:\\tools\\kilo.exe", read),
            Vec::<String>::new()
        );
        assert_eq!(
            updated_extension_binary_candidates("kilo", read),
            Vec::<String>::new()
        );
    }
}
