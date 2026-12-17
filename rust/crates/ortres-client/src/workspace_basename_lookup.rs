use ortres_paths::{is_absolute_path, is_windows_absolute_path, resolve_workspace_file_path};

pub const WORKSPACE_BASENAME_LOOKUP_LIMIT: usize = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceEntryKind {
    File,
    Directory,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceEntryCandidate {
    pub path: String,
    pub kind: WorkspaceEntryKind,
}

fn is_js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{FEFF}'
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

fn basename_of_path(path: &str) -> &str {
    let sep1 = path.rfind('/').map(|i| i + 1).unwrap_or(0);
    let sep2 = path.rfind('\\').map(|i| i + 1).unwrap_or(0);
    let idx = sep1.max(sep2);
    &path[idx..]
}

pub fn needs_workspace_basename_lookup(relative_path: &str) -> bool {
    let t = js_trim(relative_path);
    t != "." && t != ".." && !t.is_empty() && !t.contains('/') && !t.contains('\\')
}

pub fn pick_workspace_basename_match(
    basename: &str,
    entries: &[WorkspaceEntryCandidate],
) -> Option<String> {
    let target = js_trim(basename);
    if target.is_empty() {
        return None;
    }
    let files: Vec<&WorkspaceEntryCandidate> = entries
        .iter()
        .filter(|e| e.kind == WorkspaceEntryKind::File)
        .collect();
    if let Some(exact) = files.iter().find(|e| basename_of_path(&e.path) == target) {
        return Some(exact.path.clone());
    }
    let folded = target.to_lowercase();
    let folded_matches: Vec<&&WorkspaceEntryCandidate> = files
        .iter()
        .filter(|e| basename_of_path(&e.path).to_lowercase() == folded)
        .collect();
    if folded_matches.len() == 1 {
        Some(folded_matches[0].path.clone())
    } else {
        None
    }
}

fn split_path_segments(path: &str) -> Vec<String> {
    // JS split(/[\\/]+/): keeps empty first when starts with separator and empty last when ends
    let mut segments: Vec<String> = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = path.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '/' || chars[i] == '\\' {
            segments.push(current.clone());
            current.clear();
            // skip run of / and \
            while i < chars.len() && (chars[i] == '/' || chars[i] == '\\') {
                i += 1;
            }
        } else {
            current.push(chars[i]);
            i += 1;
        }
    }
    segments.push(current);
    segments
}

fn split_cwd_segments(cwd: &str) -> Vec<String> {
    split_path_segments(cwd)
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect()
}

fn strip_repeated_workspace_prefix(relative_path: &str, cwd: &str) -> Option<String> {
    if is_absolute_path(relative_path) {
        return None;
    }
    let path_segments = split_path_segments(relative_path);
    let cwd_segments = split_cwd_segments(cwd);
    let fold: Box<dyn Fn(&str) -> String> = if is_windows_absolute_path(cwd) {
        Box::new(|s: &str| s.to_lowercase())
    } else {
        Box::new(|s: &str| s.to_owned())
    };
    let max_count = std::cmp::min(cwd_segments.len(), path_segments.len().saturating_sub(1));
    for count in (1..=max_count).rev() {
        let prefix = &cwd_segments[cwd_segments.len() - count..];
        let first = &path_segments[..count];
        let mut ok = true;
        for (a, b) in prefix.iter().zip(first.iter()) {
            if fold(a) != fold(b) {
                ok = false;
                break;
            }
        }
        if ok {
            let rest = &path_segments[count..];
            let joined = rest.join("/");
            if joined.is_empty() {
                return None;
            }
            return Some(joined);
        }
    }
    None
}

pub fn workspace_link_lookup_query(relative_path: &str, cwd: &str) -> Option<String> {
    let trimmed = js_trim(relative_path);
    if trimmed.is_empty() {
        return None;
    }
    if is_absolute_path(trimmed) {
        return None;
    }
    if trimmed.len() >= 2 {
        let first = trimmed.chars().next().unwrap_or(' ');
        let second = trimmed.chars().nth(1).unwrap_or(' ');
        if (first == '.' && second == '/')
            || (first == '.' && second == '\\')
            || (trimmed.starts_with("..")
                && (trimmed[2..].starts_with('/') || trimmed[2..].starts_with('\\')))
            || (first == '~' && (second == '/' || second == '\\'))
            || trimmed.ends_with('/')
            || trimmed.ends_with('\\')
        {
            // For .. and ~ need to check more precisely
            // Simpler: regex ^(?:\.{1,2}|~)[\\/] and suffix [\\/]$
            // We'll use explicit checks
            if trimmed.starts_with("./")
                || trimmed.starts_with(".\\")
                || trimmed.starts_with("../")
                || trimmed.starts_with("..\\")
                || trimmed.starts_with("~/")
                || trimmed.starts_with("~\\")
                || trimmed.ends_with('/')
                || trimmed.ends_with('\\')
            {
                return None;
            }
        }
    }
    // Check prefix patterns more accurately
    if trimmed.starts_with("./")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("../")
        || trimmed.starts_with("..\\")
        || trimmed.starts_with("~/")
        || trimmed.starts_with("~\\")
        || trimmed.ends_with('/')
        || trimmed.ends_with('\\')
    {
        return None;
    }
    if trimmed == "." || trimmed == ".." || trimmed == "~" {
        // These are not matched by above but is_absolute_path false and needs check?
        // The regex /^(?:\.{1,2}|~)[\\/]/ requires slash after, so "." "~" ".." alone are not blocked here
        // But suffix check also requires slash, so "." alone passes. However spec for workspace_link_lookup_query says return null when starts with . .. ~ followed by / or \ or ends with / \ . So "." alone is allowed? But earlier function needsWorkspaceBasenameLookup would handle it. For "acme" case, it's allowed.
        // However for "." and "..", needsWorkspaceBasenameLookup false, but workspace_link_lookup_query should still maybe return? But spec says query returns null for those prefix patterns only, not for "." alone. So we keep.
    }
    if needs_workspace_basename_lookup(trimmed) {
        return Some(trimmed.to_owned());
    }
    if let Some(stripped) = strip_repeated_workspace_prefix(trimmed, cwd) {
        Some(stripped)
    } else {
        Some(trimmed.to_owned())
    }
}

fn workspace_qualified_path_matches(
    relative_path: &str,
    cwd: &str,
    entries: &[WorkspaceEntryCandidate],
) -> Vec<String> {
    if let Some(stripped) = strip_repeated_workspace_prefix(relative_path, cwd)
        && let Some(m) = pick_stripped_workspace_match(&stripped, cwd, entries)
    {
        return vec![m];
    }
    let suffix = relative_path.replace('\\', "/");
    let mut out = Vec::new();
    for entry in entries {
        if entry.kind != WorkspaceEntryKind::File {
            continue;
        }
        let path = entry.path.replace('\\', "/");
        if path == suffix || path.ends_with(&format!("/{}", suffix)) {
            out.push(entry.path.clone());
        }
    }
    out
}

fn pick_stripped_workspace_match(
    stripped_path: &str,
    cwd: &str,
    entries: &[WorkspaceEntryCandidate],
) -> Option<String> {
    let case_insensitive = is_windows_absolute_path(cwd);
    let key = |path: &str| {
        let normalized = path.replace('\\', "/");
        if case_insensitive {
            normalized.to_lowercase()
        } else {
            normalized
        }
    };
    let stripped_key = key(stripped_path);
    for entry in entries {
        if entry.kind != WorkspaceEntryKind::File {
            continue;
        }
        if key(&entry.path) == stripped_key {
            return Some(entry.path.clone());
        }
    }
    None
}

pub fn pick_workspace_link_match(
    relative_path: &str,
    cwd: &str,
    entries: &[WorkspaceEntryCandidate],
) -> Option<String> {
    let trimmed = js_trim(relative_path);
    if needs_workspace_basename_lookup(trimmed) {
        return pick_workspace_basename_match(trimmed, entries);
    }
    let matches = workspace_qualified_path_matches(trimmed, cwd, entries);
    if matches.len() == 1 {
        Some(matches[0].clone())
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectLinkSearch {
    pub root: String,
    pub entries: Vec<WorkspaceEntryCandidate>,
}

pub fn pick_project_link_match(
    relative_path: &str,
    searches: &[ProjectLinkSearch],
) -> Option<String> {
    let target = js_trim(relative_path);
    let is_basename = needs_workspace_basename_lookup(target);
    let folded = target.to_lowercase();
    let is_folded_match = |entry: &WorkspaceEntryCandidate| {
        entry.kind == WorkspaceEntryKind::File
            && basename_of_path(&entry.path).to_lowercase() == folded
    };
    use std::collections::HashMap;
    let mut matches: HashMap<String, String> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut root_hits = 0;
    let mut add_match = |path: String| {
        let key = if is_windows_absolute_path(&path) {
            path.replace('/', "\\")
        } else {
            path.clone()
        };
        if !matches.contains_key(&key) {
            matches.insert(key.clone(), path.clone());
            order.push(key);
        }
    };

    for search in searches {
        if is_basename {
            if !search.entries.iter().any(is_folded_match) {
                continue;
            }
            root_hits += 1;
            if let Some(m) = pick_workspace_basename_match(target, &search.entries) {
                add_match(resolve_workspace_file_path(&m, &search.root));
            }
        } else {
            for m in workspace_qualified_path_matches(target, &search.root, &search.entries) {
                add_match(resolve_workspace_file_path(&m, &search.root));
            }
        }
    }

    if is_basename && root_hits > 1 {
        for search in searches {
            for entry in &search.entries {
                if is_folded_match(entry) {
                    add_match(resolve_workspace_file_path(&entry.path, &search.root));
                }
            }
        }
    }

    if order.len() == 1 {
        let key = &order[0];
        matches.get(key).cloned()
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn f(p: &str) -> WorkspaceEntryCandidate {
        WorkspaceEntryCandidate {
            path: p.to_owned(),
            kind: WorkspaceEntryKind::File,
        }
    }
    fn d(p: &str) -> WorkspaceEntryCandidate {
        WorkspaceEntryCandidate {
            path: p.to_owned(),
            kind: WorkspaceEntryKind::Directory,
        }
    }

    #[test]
    fn basename_match() {
        let entries = vec![
            f("apps/web/src/components/ChatView.test.tsx"),
            f("apps/web/src/components/ChatView.tsx"),
        ];
        assert_eq!(
            pick_workspace_basename_match("ChatView.tsx", &entries),
            Some("apps/web/src/components/ChatView.tsx".to_owned())
        );
        assert_eq!(
            pick_workspace_basename_match("chatview.tsx", &entries),
            Some("apps/web/src/components/ChatView.tsx".to_owned())
        );
        let entries2 = vec![
            d("apps/web/src/components"),
            f("apps/web/src/components/components"),
        ];
        assert_eq!(
            pick_workspace_basename_match("components", &entries2),
            Some("apps/web/src/components/components".to_owned())
        );
        let entries3 = vec![f("src/Foo.ts"), f("src/foo.ts")];
        assert_eq!(
            pick_workspace_basename_match("foo.ts", &entries3),
            Some("src/foo.ts".to_owned())
        );
        assert_eq!(pick_workspace_basename_match("FOO.ts", &entries3), None);
    }

    #[test]
    fn needs_lookup() {
        assert!(needs_workspace_basename_lookup(" a.ts "));
        assert!(!needs_workspace_basename_lookup("."));
        assert!(!needs_workspace_basename_lookup(".."));
        assert!(!needs_workspace_basename_lookup(""));
        assert!(!needs_workspace_basename_lookup("a/b"));
        assert!(!needs_workspace_basename_lookup("a\\b"));
        assert!(!needs_workspace_basename_lookup("  "));
    }

    #[test]
    fn link_query() {
        let cwd = "/home/user/acme";
        let cases = vec![
            ("cloud/http.ts", Some("cloud/http.ts")),
            (
                "acme/packages/web/src/index.ts",
                Some("packages/web/src/index.ts"),
            ),
            ("./cloud/http.ts", None),
            ("~/acme/src/config.ts", None),
            ("packages/server/", None),
            ("/abs/x.ts", None),
            (r"C:\x.ts", None),
            ("ChatView.tsx", Some("ChatView.tsx")),
            ("user/acme/x.ts", Some("x.ts")),
            ("acme", Some("acme")),
            ("acme/", None),
            ("..\\x", None),
            ("acme\\\\pkg\\a.ts", Some("pkg/a.ts")),
            ("home/user/acme/a.ts", Some("a.ts")),
        ];
        for (input, expected) in cases {
            // Handle case with double backslash literal
            let input_fixed = if input == "acme\\\\pkg\\a.ts" {
                "acme\\\\pkg\\a.ts"
            } else {
                input
            };
            let res = workspace_link_lookup_query(input_fixed, cwd);
            assert_eq!(res.as_deref(), expected, "input {:?}", input_fixed);
        }
        assert_eq!(
            workspace_link_lookup_query("ACME\\src\\a.ts", "C:\\Users\\me\\Acme"),
            Some("src/a.ts".to_owned())
        );
        assert_eq!(
            workspace_link_lookup_query("ACME/src/a.ts", "/Users/me/Acme"),
            Some("ACME/src/a.ts".to_owned())
        );
    }

    #[test]
    fn workspace_link_match() {
        let entries = vec![
            f("packages/server/src/cloud/http.ts"),
            d("packages/server/src/cloud"),
            f("packages/web/src/api/http.ts"),
            f("packages/server/src/index.ts"),
            f("packages/web/src/index.ts"),
        ];
        let cwd = "/home/user/acme";
        assert_eq!(
            pick_workspace_link_match("cloud/http.ts", cwd, &entries),
            Some("packages/server/src/cloud/http.ts".to_owned())
        );
        assert_eq!(
            pick_workspace_link_match("acme/packages/web/src/index.ts", cwd, &entries),
            Some("packages/web/src/index.ts".to_owned())
        );
        assert_eq!(
            pick_workspace_link_match("src/index.ts", cwd, &entries),
            None
        );
        assert_eq!(pick_workspace_link_match("ud/http.ts", cwd, &entries), None);
        assert_eq!(
            pick_workspace_link_match("http.ts", cwd, &entries),
            Some("packages/server/src/cloud/http.ts".to_owned())
        );
        assert_eq!(
            pick_workspace_link_match("index.ts", cwd, &entries),
            Some("packages/server/src/index.ts".to_owned())
        );
        assert_eq!(
            pick_workspace_link_match("packages\\web\\src\\index.ts", cwd, &entries),
            Some("packages/web/src/index.ts".to_owned())
        );

        assert_eq!(
            pick_workspace_link_match(
                "acme\\SRC\\A.ts",
                "C:\\work\\Acme",
                &[f("src\\a.ts"), f("src/A.ts")]
            ),
            Some("src\\a.ts".to_owned())
        );
        assert_eq!(
            pick_workspace_link_match("acme/SRC/a.ts", "/work/acme", &[f("src/a.ts")]),
            None
        );
    }

    #[test]
    fn project_link_match() {
        let search1 = ProjectLinkSearch {
            root: "/home/user/app-c".to_owned(),
            entries: vec![],
        };
        let search2 = ProjectLinkSearch {
            root: "/home/user/app-b".to_owned(),
            entries: vec![f("src/api/rules/categories.ts")],
        };
        assert_eq!(
            pick_project_link_match("rules/categories.ts", &[search1.clone(), search2.clone()]),
            Some("/home/user/app-b/src/api/rules/categories.ts".to_owned())
        );

        let search3 = ProjectLinkSearch {
            root: "/home/user/reports".to_owned(),
            entries: vec![f("docs/handoff.txt")],
        };
        let search4 = ProjectLinkSearch {
            root: "/home/user/reports/docs".to_owned(),
            entries: vec![f("handoff.txt")],
        };
        assert_eq!(
            pick_project_link_match("handoff.txt", &[search3, search4]),
            Some("/home/user/reports/docs/handoff.txt".to_owned())
        );

        let search5 = ProjectLinkSearch {
            root: "C:\\Reports".to_owned(),
            entries: vec![f("docs/handoff.txt")],
        };
        let search6 = ProjectLinkSearch {
            root: "C:/Reports/docs/".to_owned(),
            entries: vec![f("handoff.txt")],
        };
        assert_eq!(
            pick_project_link_match("handoff.txt", &[search5, search6]),
            Some("C:\\Reports\\docs\\handoff.txt".to_owned())
        );

        let search7a = ProjectLinkSearch {
            root: "/home/user/app-b".to_owned(),
            entries: vec![f("src/api/rules/categories.ts")],
        };
        let search7b = ProjectLinkSearch {
            root: "/home/user/app-c".to_owned(),
            entries: vec![f("src/api/rules/categories.ts")],
        };
        assert_eq!(
            pick_project_link_match("rules/categories.ts", &[search7a, search7b]),
            None
        );

        let search8a = ProjectLinkSearch {
            root: "/reports".to_owned(),
            entries: vec![f("notes/HANDOFF.txt")],
        };
        let search8b = ProjectLinkSearch {
            root: "/support".to_owned(),
            entries: vec![f("current/Handoff.txt"), f("archive/HANDOFF.txt")],
        };
        assert_eq!(
            pick_project_link_match("handoff.txt", &[search8a, search8b]),
            None
        );

        let search9a = ProjectLinkSearch {
            root: "/home/user/reports".to_owned(),
            entries: vec![f("quarter/docs/handoff.txt"), f("archive/docs/handoff.txt")],
        };
        let search9b = ProjectLinkSearch {
            root: "/home/user/reports/quarter".to_owned(),
            entries: vec![f("docs/handoff.txt")],
        };
        let search9c = ProjectLinkSearch {
            root: "/home/user/reports/quarter/docs".to_owned(),
            entries: vec![f("handoff.txt")],
        };
        assert_eq!(
            pick_project_link_match("docs/handoff.txt", &[search9a, search9b, search9c]),
            None
        );

        for (cited, other) in [
            ("handoff.txt", "archive/handoff.txt"),
            ("HANDOFF.txt", "archive/Handoff.txt"),
        ] {
            let s1 = ProjectLinkSearch {
                root: "/home/user/reports".to_owned(),
                entries: vec![f(&format!("team/docs/{cited}")), f(other)],
            };
            let s2 = ProjectLinkSearch {
                root: "/home/user/reports/team".to_owned(),
                entries: vec![f(&format!("docs/{cited}"))],
            };
            let s3 = ProjectLinkSearch {
                root: "/home/user/reports/team/docs".to_owned(),
                entries: vec![f(cited)],
            };
            assert_eq!(
                pick_project_link_match("handoff.txt", &[s1, s2, s3]),
                None,
                "cited {}",
                cited
            );
        }

        let s10a = ProjectLinkSearch {
            root: "C:\\R".to_owned(),
            entries: vec![f("a/x.ts")],
        };
        let s10b = ProjectLinkSearch {
            root: "C:/R/a".to_owned(),
            entries: vec![f("x.ts")],
        };
        assert_eq!(
            pick_project_link_match("x.ts", &[s10a.clone(), s10b.clone()]),
            Some("C:\\R\\a\\x.ts".to_owned())
        );

        let s11a = ProjectLinkSearch {
            root: "C:\\R".to_owned(),
            entries: vec![f("a/X.ts")],
        };
        let s11b = ProjectLinkSearch {
            root: "c:\\r\\a".to_owned(),
            entries: vec![f("x.ts")],
        };
        assert_eq!(pick_project_link_match("x.ts", &[s11a, s11b]), None);

        let s12 = ProjectLinkSearch {
            root: "/r".to_owned(),
            entries: vec![f("~/x.ts")],
        };
        assert_eq!(
            pick_project_link_match("x.ts", &[s12]),
            Some("~/x.ts".to_owned())
        );

        assert_eq!(pick_project_link_match("x.ts", &[]), None);

        let s13 = ProjectLinkSearch {
            root: "/r/".to_owned(),
            entries: vec![f("a/x.ts")],
        };
        assert_eq!(
            pick_project_link_match("X.TS", &[s13]),
            Some("/r/a/x.ts".to_owned())
        );
    }
}
