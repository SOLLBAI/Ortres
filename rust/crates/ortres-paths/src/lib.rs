//! Pure path helpers the server uses to answer file RPCs, ported from
//! `packages/shared/src/path.ts` and `expandHomePath` in
//! `packages/provider-core/src/server/pathExpansion.ts`.

/// Joins a home directory with a `~`-relative value the way Node's `path.join` does.
pub fn expand_home_path(value: &str, home: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    if value == "~" {
        return home.to_string();
    }
    if value.starts_with("~/") || value.starts_with("~\\") {
        return node_join(home, &value[2..], cfg!(windows));
    }
    value.to_string()
}

/// Node's `path.join(home, rest)`: empty parts are skipped and the result is normalized.
fn node_join(home: &str, rest: &str, windows: bool) -> String {
    let joined = match (home.is_empty(), rest.is_empty()) {
        (true, true) => return ".".to_string(),
        (true, false) => rest.to_string(),
        (false, true) => home.to_string(),
        (false, false) => format!("{home}{}{rest}", if windows { '\\' } else { '/' }),
    };
    if windows {
        normalize_win32_path(&joined)
    } else {
        normalize_posix_path(&joined)
    }
}

/// Node's `normalizeString`: drops empty and `.` segments and resolves `..`.
fn normalize_segments<'a>(
    segments: impl Iterator<Item = &'a str>,
    allow_above_root: bool,
) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for segment in segments {
        match segment {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|last| *last != "..") {
                    out.pop();
                } else if allow_above_root {
                    out.push("..");
                }
            }
            _ => out.push(segment),
        }
    }
    out
}

/// Node's `path.posix.normalize`.
pub fn normalize_posix_path(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut tail = normalize_segments(path.split('/'), !absolute).join("/");
    if tail.is_empty() && !absolute {
        tail = ".".to_string();
    }
    if !tail.is_empty() && path.ends_with('/') {
        tail.push('/');
    }
    if absolute { format!("/{tail}") } else { tail }
}

/// Node's `path.win32.normalize`.
pub fn normalize_win32_path(path: &str) -> String {
    let bytes = path.as_bytes();
    let (device, absolute, rest) =
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let absolute = bytes.len() > 2 && is_sep(bytes[2]);
            (&path[..2], absolute, &path[if absolute { 3 } else { 2 }..])
        } else if bytes.len() > 2 && is_sep(bytes[0]) && is_sep(bytes[1]) && !is_sep(bytes[2]) {
            unc_device(path)
        } else {
            ("", bytes.first().copied().is_some_and(is_sep), path)
        };
    let mut tail = normalize_segments(rest.split(['/', '\\']), !absolute).join("\\");
    if tail.is_empty() && !absolute {
        tail = ".".to_string();
    }
    if !tail.is_empty() && bytes.last().copied().is_some_and(is_sep) {
        tail.push('\\');
    }
    let device = device.replace('/', "\\");
    if absolute {
        format!("{device}\\{tail}")
    } else {
        format!("{device}{tail}")
    }
}

/// Splits `\\server\share` off a UNC path; anything shorter is a plain rooted path.
fn unc_device(path: &str) -> (&str, bool, &str) {
    let mut parts = path[2..]
        .match_indices(['/', '\\'])
        .map(|(index, _)| index + 2);
    let Some(server_end) = parts.next().filter(|end| *end > 2) else {
        return ("", true, path);
    };
    let share_end = parts.next().unwrap_or(path.len());
    if share_end == server_end + 1 {
        return ("", true, path);
    }
    let rest = if share_end < path.len() {
        &path[share_end + 1..]
    } else {
        ""
    };
    (&path[..share_end], true, rest)
}

fn is_sep(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

/// `^[a-zA-Z]:([/\\]|$)`: a drive letter, a colon, and then a separator or the end.
pub fn is_windows_drive_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || is_sep(bytes[2]))
}

pub fn is_unc_path(value: &str) -> bool {
    value.starts_with("\\\\")
}

/// Windows treats `/` and `\` alike, so any two leading separators name a UNC
/// or device path.
pub fn is_network_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && is_sep(bytes[0]) && is_sep(bytes[1])
}

fn ascii_eq_ignore_case(bytes: &[u8], expected: &[u8]) -> bool {
    bytes.eq_ignore_ascii_case(expected)
}

/// A `\\wsl.localhost\<distro>` or `\\wsl$\<distro>` share: a WSL distro's files
/// seen from Windows over 9P.
pub fn is_wsl_share_path(value: &str) -> bool {
    let trimmed = value.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 2 || !is_sep(bytes[0]) || !is_sep(bytes[1]) {
        return false;
    }
    let mut index = 2;
    // `(?:[?.][\\/]UNC[\\/])?`, the device-path form of a share.
    if index < bytes.len()
        && (bytes[index] == b'?' || bytes[index] == b'.')
        && index + 1 < bytes.len()
        && is_sep(bytes[index + 1])
        && bytes.len() >= index + 6
        && ascii_eq_ignore_case(&bytes[index + 2..index + 5], b"UNC")
        && is_sep(bytes[index + 5])
    {
        index += 6;
    }
    if bytes.len() < index + 3 || !ascii_eq_ignore_case(&bytes[index..index + 3], b"wsl") {
        return false;
    }
    index += 3;
    if index < bytes.len() && bytes[index] == b'$' {
        index += 1;
    } else if bytes.len() >= index + 10
        && ascii_eq_ignore_case(&bytes[index..index + 10], b".localhost")
    {
        index += 10;
    } else {
        return false;
    }
    index < bytes.len() && is_sep(bytes[index])
}

pub fn is_windows_absolute_path(value: &str) -> bool {
    is_unc_path(value) || is_windows_drive_path(value)
}

pub fn is_explicit_relative_path(value: &str) -> bool {
    value == "."
        || value == ".."
        || value.starts_with("./")
        || value.starts_with("../")
        || value.starts_with(".\\")
        || value.starts_with("..\\")
}

// Bare C: means the current directory on C, not its root; require the drive separator.
fn is_root_path(value: &str) -> bool {
    if value == "/" || value == "\\" {
        return true;
    }
    let bytes = value.as_bytes();
    bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && is_sep(bytes[2])
}

fn trim_trailing_path_separators(value: &str) -> String {
    if value.is_empty() || is_root_path(value) {
        return value.to_string();
    }
    let trimmed = if value.starts_with('/') {
        value.trim_end_matches('/')
    } else {
        value.trim_end_matches(['/', '\\'])
    };
    if trimmed.is_empty() {
        return value.to_string();
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    }
}

pub fn normalize_project_path_for_dispatch(value: &str) -> String {
    trim_trailing_path_separators(value.trim())
}

pub fn normalize_project_path_for_comparison(value: &str) -> String {
    let normalized = normalize_project_path_for_dispatch(value);
    if is_windows_drive_path(&normalized) || is_unc_path(&normalized) {
        return normalized.replace('/', "\\").to_lowercase();
    }
    normalized
}

/// Browser URL parsers write `C:/foo` as `/C:/foo` for file URLs.
pub fn strip_slash_prefixed_windows_drive(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && is_sep(bytes[3])
    {
        return &path[1..];
    }
    path
}

pub fn file_basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return path;
    }
    match trimmed.bytes().rposition(is_sep) {
        Some(index) => &trimmed[index + 1..],
        None => trimmed,
    }
}

pub fn workspace_relative_file_path(path: &str, workspace_root: Option<&str>) -> Option<String> {
    let root = workspace_root.filter(|root| !root.is_empty())?;
    let case_insensitive = is_windows_absolute_path(strip_slash_prefixed_windows_drive(root))
        || (is_network_path(root) && is_unc_path(path));
    let normalized_path = if case_insensitive {
        strip_slash_prefixed_windows_drive(&path.replace('\\', "/")).to_string()
    } else {
        path.to_string()
    };
    let normalized_root = if case_insensitive {
        strip_slash_prefixed_windows_drive(&root.replace('\\', "/"))
            .trim_end_matches('/')
            .to_string()
    } else {
        root.trim_end_matches('/').to_string()
    };
    let path_for_compare = if case_insensitive {
        normalized_path.to_lowercase()
    } else {
        normalized_path.clone()
    };
    let root_for_compare = if case_insensitive {
        normalized_root.to_lowercase()
    } else {
        normalized_root.clone()
    };
    if path_for_compare.trim_end_matches('/') == root_for_compare {
        return Some(".".to_string());
    }
    if !path_for_compare.starts_with(&format!("{root_for_compare}/")) {
        return None;
    }
    let relative_path = normalized_path
        .get(normalized_root.len() + 1..)?
        .to_string();
    // `/repo/../x` starts with the root but escapes it; the server rejects that as a
    // workspace path.
    let mut depth = 0i32;
    for segment in relative_path.split('/') {
        if segment == ".." {
            depth -= 1;
        } else if !segment.is_empty() && segment != "." {
            depth += 1;
        }
        if depth < 0 {
            return None;
        }
    }
    Some(relative_path)
}

pub fn is_absolute_path(value: &str) -> bool {
    value.starts_with('/') || is_windows_absolute_path(value)
}

/// Both ~/ and ~\ home prefixes are expanded by the destination server.
pub fn is_host_path(value: &str) -> bool {
    is_absolute_path(value) || value.starts_with("~/") || value.starts_with("~\\")
}

pub fn resolve_workspace_file_path(path: &str, workspace_root: &str) -> String {
    if is_absolute_path(path) || path.starts_with("~/") || path.starts_with("~\\") {
        return path.to_string();
    }
    let base = workspace_root.trim_end_matches(['/', '\\']);
    if is_windows_absolute_path(workspace_root) {
        format!("{base}\\{}", path.replace('/', "\\"))
    } else {
        format!("{base}/{path}")
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn recognizes_wsl_shares_and_nothing_else() {
        assert!(is_wsl_share_path("\\\\wsl.localhost\\Ubuntu\\home"));
        assert!(is_wsl_share_path("\\\\wsl$\\Ubuntu"));
        assert!(is_wsl_share_path(" //WSL.LOCALHOST/Ubuntu/home"));
        assert!(is_wsl_share_path("\\\\?\\UNC\\wsl.localhost\\Ubuntu\\repo"));
        assert!(is_wsl_share_path("\\\\.\\UNC\\wsl$\\Ubuntu\\repo"));
        assert!(!is_wsl_share_path("\\\\?\\C:\\work\\repo"));
        assert!(!is_wsl_share_path("\\\\wslserver\\share"));
        assert!(!is_wsl_share_path("\\\\fileserver\\wsl.localhost"));
        assert!(!is_wsl_share_path("C:\\work\\repo"));
    }

    #[test]
    fn recognizes_windows_and_network_paths() {
        assert!(is_windows_drive_path("C:/work"));
        assert!(is_windows_drive_path("c:\\work"));
        assert!(is_windows_drive_path("C:"));
        assert!(!is_windows_drive_path("/repo"));
        assert!(is_unc_path("\\\\server\\share"));
        assert!(!is_unc_path("/repo"));
        assert!(is_network_path("//host/share"));
        assert!(is_network_path("\\\\host"));
        assert!(!is_network_path("/host"));
        assert!(is_windows_absolute_path("\\\\server\\share"));
        assert!(is_windows_absolute_path("C:\\repo"));
        assert!(!is_windows_absolute_path("/repo"));
        assert!(is_absolute_path("/repo"));
        assert!(is_absolute_path("C:\\repo"));
        assert!(!is_absolute_path("repo"));
        assert!(is_host_path("~/repo"));
        assert!(is_host_path("~\\repo"));
        assert!(!is_host_path("repo"));
    }

    #[test]
    fn recognizes_explicit_relative_paths() {
        assert!(is_explicit_relative_path(".."));
        assert!(is_explicit_relative_path("."));
        assert!(is_explicit_relative_path("./a"));
        assert!(is_explicit_relative_path("..\\a"));
        assert!(!is_explicit_relative_path("..."));
        assert!(!is_explicit_relative_path("src"));
    }

    #[test]
    fn resolves_literal_paths_within_a_workspace() {
        assert_eq!(
            resolve_workspace_file_path("report:123", "/workspace"),
            "/workspace/report:123"
        );
        assert_eq!(
            resolve_workspace_file_path("src/file", "C:\\Workspace\\"),
            "C:\\Workspace\\src\\file"
        );
        assert_eq!(
            resolve_workspace_file_path("~/report:123", "/workspace"),
            "~/report:123"
        );
        assert_eq!(
            resolve_workspace_file_path("/abs/file", "/workspace"),
            "/abs/file"
        );
    }

    #[test]
    fn normalizes_a_bare_windows_drive_root() {
        assert_eq!(normalize_project_path_for_dispatch("C:"), "C:\\");
        assert_eq!(normalize_project_path_for_comparison("C:"), "c:\\");
        assert_eq!(
            normalize_project_path_for_comparison("C:"),
            normalize_project_path_for_comparison("C:\\")
        );
        assert_eq!(
            normalize_project_path_for_comparison("C:"),
            normalize_project_path_for_comparison("C:/")
        );
        assert_eq!(
            normalize_project_path_for_dispatch("C:\\repo\\"),
            "C:\\repo"
        );
        assert_eq!(normalize_project_path_for_dispatch(" /repo/ "), "/repo");
        assert_eq!(
            normalize_project_path_for_comparison("C:\\Repo\\"),
            "c:\\repo"
        );
    }

    #[test]
    fn strips_a_slash_prefixed_windows_drive() {
        assert_eq!(strip_slash_prefixed_windows_drive("/C:/repo"), "C:/repo");
        assert_eq!(strip_slash_prefixed_windows_drive("/C:\\repo"), "C:\\repo");
        assert_eq!(strip_slash_prefixed_windows_drive("/repo"), "/repo");
        assert_eq!(strip_slash_prefixed_windows_drive("C:/repo"), "C:/repo");
    }

    #[test]
    fn basenames_a_path() {
        assert_eq!(file_basename("/repo/src/main.ts"), "main.ts");
        assert_eq!(file_basename("C:\\repo\\main.ts"), "main.ts");
        assert_eq!(file_basename("/repo/a\\b.txt"), "b.txt");
        assert_eq!(file_basename("/repo/"), "repo");
        assert_eq!(file_basename("////"), "////");
    }

    #[test]
    fn expands_a_home_path() {
        assert_eq!(expand_home_path("", "H"), "");
        assert_eq!(expand_home_path("~", "H"), "H");
        assert_eq!(expand_home_path("~x", "H"), "~x");
        assert_eq!(expand_home_path("/a", "H"), "/a");
    }

    // regression: Node's path.join normalizes `.` and `..`; Path::join kept them.
    #[test]
    fn joins_like_node_path_join() {
        let cases = [
            ("a/../b", "C:\\Users\\me\\b", "/home/me/b"),
            ("./x//y/", "C:\\Users\\me\\x\\y\\", "/home/me/x/y/"),
            ("..\\..\\up", "C:\\up", "/home/me/..\\..\\up"),
            ("a\\b/c/", "C:\\Users\\me\\a\\b\\c\\", "/home/me/a\\b/c/"),
            (".", "C:\\Users\\me", "/home/me"),
            ("", "C:\\Users\\me", "/home/me"),
            ("..", "C:\\Users", "/home"),
        ];
        for (rest, win32, posix) in cases {
            assert_eq!(
                node_join("C:\\Users\\me", rest, true),
                win32,
                "win32 {rest:?}"
            );
            assert_eq!(node_join("/home/me", rest, false), posix, "posix {rest:?}");
        }
        assert_eq!(
            node_join("\\\\srv\\share", "a/../b", true),
            "\\\\srv\\share\\b"
        );
        assert_eq!(node_join("H", "code", true), "H\\code");
        assert_eq!(node_join("\\\\srv\\share", "..", true), "\\\\srv\\share\\");
        assert_eq!(node_join("\\\\srv", "x", true), "\\\\srv\\x\\");
        assert_eq!(node_join("\\x", "..\\..\\y", true), "\\y");
        assert_eq!(node_join("C:", "x", true), "C:\\x");
    }

    #[cfg(windows)]
    #[test]
    fn joins_a_home_path_with_windows_separators() {
        assert_eq!(expand_home_path("~/code", "H"), "H\\code");
    }

    #[cfg(not(windows))]
    #[test]
    fn joins_a_home_path_with_slashes() {
        assert_eq!(expand_home_path("~/code", "H"), "H/code");
    }

    #[test]
    fn relates_a_path_to_a_workspace_root() {
        let cases: &[(&str, &str, Option<&str>)] = &[
            // regression: #9309 POSIX paths compare case-sensitively, Windows paths do not
            ("/Repo/Project/src/main.ts", "/repo/project", None),
            (
                "C:/USERS/mike/t3code/main.ts",
                "c:/users/MIKE/t3code",
                Some("main.ts"),
            ),
            ("/repo/project-two/a.ts", "/repo/project", None),
            // regression: #16354 a `..` that leaves the root is a host path, not a workspace path
            ("/repo/project/../other/notes.md", "/repo/project", None),
            (
                "C:\\repo\\project\\src\\..\\..\\notes.md",
                "C:\\repo\\project",
                None,
            ),
            (
                "/repo/project/docs/a/../b.md",
                "/repo/project",
                Some("docs/a/../b.md"),
            ),
            ("/repo/a\\b.txt", "/repo", Some("a\\b.txt")),
            ("/repo/a/b.txt", "/repo", Some("a/b.txt")),
            ("/repo/a\\", "/repo", Some("a\\")),
            ("/repo/..\\notes.md", "/repo", Some("..\\notes.md")),
            ("/repo/a\\/../../notes.md", "/repo", None),
            ("/repo\\project/a.txt", "/repo\\project/", Some("a.txt")),
            ("/repo/project/a.txt", "/repo\\project", None),
            ("/repo\\project/a.txt", "/repo/project", None),
            ("C:\\Repo\\src\\main.ts", "c:/repo/", Some("src/main.ts")),
            ("/C:/Repo/src/main.ts", "c:\\repo", Some("src/main.ts")),
            ("C:\\Repo\\src\\main.ts", "/c:/repo", Some("src/main.ts")),
            (
                "\\\\SERVER\\Share\\Repo\\src\\main.ts",
                "\\\\server\\share\\repo",
                Some("src/main.ts"),
            ),
            (
                "\\\\SERVER\\Share\\Repo\\src\\main.ts",
                "//server/share/repo",
                Some("src/main.ts"),
            ),
            (
                "//server/share/a\\b.txt",
                "//server/share",
                Some("a\\b.txt"),
            ),
            (
                "\\\\server\\share\\repo\\..\\notes.md",
                "\\\\server\\share\\repo",
                None,
            ),
        ];
        for (path, workspace_root, expected) in cases {
            assert_eq!(
                workspace_relative_file_path(path, Some(workspace_root)),
                expected.map(str::to_string),
                "relating {path} to {workspace_root}"
            );
        }
    }

    #[test]
    fn has_no_relative_path_without_a_root() {
        assert_eq!(workspace_relative_file_path("/repo/a.txt", None), None);
        assert_eq!(workspace_relative_file_path("/repo/a.txt", Some("")), None);
        assert_eq!(
            workspace_relative_file_path("/repo", Some("/repo")),
            Some(".".to_string())
        );
    }
}
