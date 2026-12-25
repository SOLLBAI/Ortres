#![allow(clippy::type_complexity)]

//! Port of `packages/shared/src/fileLinks.ts`: file URLs, `path:line` positions and file-chip
//! labels.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use icu_normalizer::ComposingNormalizerBorrowed;
use ortres_paths::{file_basename, strip_slash_prefixed_windows_drive};
use regex::Regex;
use url::Url;

use crate::js_text::js_trim;

static POSITION_SUFFIX: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r":([0-9]+)(?::([0-9]+)|-([0-9]+))?$").ok());
static POSITION_HASH: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^#[Ll]([0-9]+)(?:[Cc]([0-9]+)|-[Ll]?([0-9]+))?$").ok());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileUrl {
    pub path: String,
    pub hash: String,
}

fn url_hostname(host: &str) -> Option<String> {
    let url = Url::parse(&format!("file://{}/", urlencoding::encode(host))).ok()?;
    Some(url.host_str().unwrap_or_default().to_owned())
}

/// `parseFileUrlHref`. Keeps paths percent-encoded to avoid double decoding. `localhost` and
/// `local_hostname` (the machine the path lives on) are local authorities; any other becomes a
/// UNC share.
pub fn parse_file_url_href(href: &str, local_hostname: Option<&str>) -> Option<FileUrl> {
    let scheme = js_trim(href).get(..5)?;
    if !scheme.eq_ignore_ascii_case("file:") {
        return None;
    }
    let url = Url::parse(href).ok().filter(|url| url.scheme() == "file")?;
    let host = url.host_str().unwrap_or_default();
    // System hostnames need not be valid URL authorities; those cannot match a file URI.
    let local_host = local_hostname
        .filter(|name| !host.is_empty() && !name.is_empty())
        .and_then(url_hostname)
        .unwrap_or_default();
    let is_local = host.is_empty() || host == "localhost" || host == local_host;
    let path = if is_local {
        url.path().to_owned()
    } else {
        format!("\\\\{host}{}", url.path().replace('/', "\\"))
    };
    if path.is_empty() {
        return None;
    }
    let hash = url
        .fragment()
        .filter(|fragment| !fragment.is_empty())
        .map_or_else(String::new, |fragment| format!("#{fragment}"));
    Some(FileUrl {
        path: strip_slash_prefixed_windows_drive(&path).to_owned(),
        hash,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilePathPosition {
    pub path: String,
    pub line: Option<u64>,
    pub column: Option<u64>,
    /// The last line of a range such as `:42-64`. Editors open at `line`.
    pub end_line: Option<u64>,
}

/// `path` without a `:12`, `:12:5` or `:42-64` ending.
pub fn without_position_suffix(path: &str) -> &str {
    POSITION_SUFFIX
        .as_ref()
        .and_then(|pattern| pattern.find(path))
        .map_or(path, |suffix| &path[..suffix.start()])
}

/// `splitFilePathPosition`
pub fn split_file_path_position(path: &str, hash: &str) -> FilePathPosition {
    let suffix = POSITION_SUFFIX
        .as_ref()
        .and_then(|pattern| pattern.captures(path));
    let bare = if suffix.is_some() {
        without_position_suffix(path)
    } else {
        path
    };
    let position = suffix.or_else(|| {
        POSITION_HASH
            .as_ref()
            .and_then(|pattern| pattern.captures(hash))
    });
    let number = |group: usize| -> Option<u64> {
        position
            .as_ref()?
            .get(group)?
            .as_str()
            .parse()
            .ok()
            .filter(|value| *value > 0)
    };
    let line = number(1);
    FilePathPosition {
        path: bare.to_owned(),
        line,
        column: number(2),
        end_line: number(3).filter(|end| line.is_some_and(|line| *end > line)),
    }
}

/// `buildFileLinkParentSuffixByPath`: for files that share a name, the shortest run of parent
/// folders (two at least) that tells each apart, by path with `/` separators.
pub fn build_file_link_parent_suffix_by_path(file_paths: &[String]) -> HashMap<String, String> {
    let mut groups: HashMap<String, HashSet<String>> = HashMap::new();
    for file_path in file_paths {
        let path = file_path.replace('\\', "/");
        let name = path.split('/').rfind(|segment| !segment.is_empty());
        if let Some(name) = name.map(str::to_owned) {
            groups.entry(name).or_default().insert(path);
        }
    }

    let mut suffix_by_path = HashMap::new();
    for paths in groups.into_values().filter(|paths| paths.len() > 1) {
        let parents: Vec<(&String, Vec<&str>)> = paths
            .iter()
            .map(|path| {
                let mut segments: Vec<&str> = path
                    .split('/')
                    .filter(|segment| !segment.is_empty())
                    .collect();
                segments.pop();
                (path, segments)
            })
            .collect();
        let mut suffix_counts: HashMap<String, usize> = HashMap::new();
        for (_, segments) in &parents {
            for start in 0..segments.len() {
                *suffix_counts
                    .entry(segments[start..].join("/"))
                    .or_default() += 1;
            }
        }
        for (path, segments) in &parents {
            if segments.is_empty() {
                continue;
            }
            let is_unique = |depth: usize| {
                suffix_counts.get(&segments[segments.len() - depth..].join("/")) == Some(&1)
            };
            let depth = (1..=segments.len())
                .find(|depth| is_unique(*depth))
                .unwrap_or(segments.len())
                .max(2)
                .min(segments.len());
            suffix_by_path.insert(
                (*path).clone(),
                segments[segments.len() - depth..].join("/"),
            );
        }
    }
    suffix_by_path
}

/// `fileLinkLabel`
pub fn file_link_label(
    file: &FilePathPosition,
    parent_suffix_by_path: &HashMap<String, String>,
) -> String {
    let mut label = file_basename(&file.path).to_owned();
    let suffix = parent_suffix_by_path.get(&file.path.replace('\\', "/"));
    let position = file.line.map(|line| match (file.end_line, file.column) {
        (Some(end), _) => format!("L{line}–{end}"),
        (None, Some(column)) => format!("L{line}:C{column}"),
        (None, None) => format!("L{line}"),
    });
    for part in [suffix, position.as_ref()].into_iter().flatten() {
        if !label.is_empty() {
            label.push_str(" · ");
        }
        label.push_str(part);
    }
    // macOS stores many names in NFD; compose them for display only.
    ComposingNormalizerBorrowed::new_nfc()
        .normalize(&label)
        .into_owned()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn suffixes(paths: &[&str]) -> Vec<(String, String)> {
        let paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
        let mut found: Vec<_> = build_file_link_parent_suffix_by_path(&paths)
            .into_iter()
            .collect();
        found.sort();
        found
    }

    // fileLinks.test.ts:11
    #[test]
    fn preserves_suffixes() {
        let cases: [(&[&str], &[(&str, &str)]); 10] = [
            (
                &["", "/", "index.ts", "/repo/src/index.ts"],
                &[("/repo/src/index.ts", "repo/src")],
            ),
            (&["/repo/a.ts", "/repo/b.ts", "/repo/a.ts"], &[]),
            (
                &["/repo/src/index.ts", "/repo/test/index.ts"],
                &[
                    ("/repo/src/index.ts", "repo/src"),
                    ("/repo/test/index.ts", "repo/test"),
                ],
            ),
            (
                &["/repo/a/src/index.ts", "/repo/b/src/index.ts"],
                &[
                    ("/repo/a/src/index.ts", "a/src"),
                    ("/repo/b/src/index.ts", "b/src"),
                ],
            ),
            (
                &["/a/pkg/src/index.ts", "/b/pkg/src/index.ts"],
                &[
                    ("/a/pkg/src/index.ts", "a/pkg/src"),
                    ("/b/pkg/src/index.ts", "b/pkg/src"),
                ],
            ),
            (
                &["src/index.ts", "/repo/src/index.ts"],
                &[("/repo/src/index.ts", "repo/src"), ("src/index.ts", "src")],
            ),
            (
                &["/repo//src/index.ts", "/repo/src/index.ts"],
                &[
                    ("/repo//src/index.ts", "repo/src"),
                    ("/repo/src/index.ts", "repo/src"),
                ],
            ),
            (&[r"C:\repo\src\index.ts", "C:/repo/src/index.ts"], &[]),
            (
                &[r"C:\repo\src\index.ts", r"D:\repo\src\index.ts"],
                &[
                    ("C:/repo/src/index.ts", "C:/repo/src"),
                    ("D:/repo/src/index.ts", "D:/repo/src"),
                ],
            ),
            (
                &[r"\\one\share\src\index.ts", r"\\two\share\src\index.ts"],
                &[
                    ("//one/share/src/index.ts", "one/share/src"),
                    ("//two/share/src/index.ts", "two/share/src"),
                ],
            ),
        ];
        for (paths, expected) in cases {
            let expected: Vec<(String, String)> = expected
                .iter()
                .map(|(path, suffix)| ((*path).to_owned(), (*suffix).to_owned()))
                .collect();
            assert_eq!(suffixes(paths), expected, "{paths:?}");
        }
    }

    // fileLinks.test.ts:72, without its count of `Array.prototype.join` calls
    #[test]
    fn tells_a_large_group_of_the_same_name_apart() {
        let paths: Vec<String> = (0..128)
            .map(|index| format!("/repo/packages/pkg-{index}/src/index.ts"))
            .collect();
        let expected: HashMap<String, String> = paths
            .iter()
            .enumerate()
            .map(|(index, path)| (path.clone(), format!("pkg-{index}/src")))
            .collect();
        assert_eq!(build_file_link_parent_suffix_by_path(&paths), expected);
    }

    // fileLinks.test.ts:85
    #[test]
    fn parses_file_urls() {
        for (href, path, hash, local_hostname) in [
            (
                "file:///D:/Programme/t3code/OpenInPicker.tsx#L69",
                "D:/Programme/t3code/OpenInPicker.tsx",
                "#L69",
                None,
            ),
            (
                "file://server/share/workspace-image.svg",
                r"\\server\share\workspace-image.svg",
                "",
                Some("box-node"),
            ),
            (
                "file://localhost/home/me/notes.md",
                "/home/me/notes.md",
                "",
                None,
            ),
            // GNU `ls --hyperlink` names the machine's own hostname.
            (
                "file://box-node/var/tmp/report.txt",
                "/var/tmp/report.txt",
                "",
                Some("Box-Node"),
            ),
            (
                "file://1234/var/tmp/report.txt",
                "/var/tmp/report.txt",
                "",
                Some("1234"),
            ),
            (
                "file://böx/var/tmp/report.txt",
                "/var/tmp/report.txt",
                "",
                Some("böx"),
            ),
            (
                "file://server/share/report.txt",
                r"\\server\share\report.txt",
                "",
                Some("09"),
            ),
            (
                "file://a/share/report.txt",
                r"\\a\share\report.txt",
                "",
                Some("a#b"),
            ),
        ] {
            assert_eq!(
                parse_file_url_href(href, local_hostname),
                Some(FileUrl {
                    path: path.to_owned(),
                    hash: hash.to_owned(),
                }),
                "{href}"
            );
        }
    }

    // fileLinks.test.ts:114
    #[test]
    fn keeps_percent_encoding_so_the_caller_decodes_once() {
        let path = |href: &str| parse_file_url_href(href, None).unwrap().path;
        assert_eq!(
            path("file:///Users/julius/project/file%2520name.md"),
            "/Users/julius/project/file%2520name.md"
        );
        assert_eq!(
            path("file:///c%3A/Users/x/shot.png"),
            "/c%3A/Users/x/shot.png"
        );
    }

    // fileLinks.test.ts:121 and 125
    #[test]
    fn rejects_what_is_no_file_url() {
        for href in [
            "https://example.com/a.ts",
            "file://%",
            "/Users/julius/a.ts",
            "d:x",
            "",
            "é:x",
        ] {
            assert_eq!(parse_file_url_href(href, None), None, "{href}");
        }
    }

    fn at(
        path: &str,
        line: Option<u64>,
        column: Option<u64>,
        end_line: Option<u64>,
    ) -> FilePathPosition {
        FilePathPosition {
            path: path.to_owned(),
            line,
            column,
            end_line,
        }
    }

    // fileLinks.test.ts:138
    #[test]
    fn splits_positions() {
        for (path, hash, line, column, end_line) in [
            ("src/main.ts:12:5", "", Some(12), Some(5), None),
            ("src/main.ts", "#L18C2", Some(18), Some(2), None),
            ("src/main.ts:3", "#L18C2", Some(3), None, None),
            ("src/main.ts:0", "", None, None, None),
            ("src/main.ts:42-64", "", Some(42), None, Some(64)),
            ("src/main.ts", "#L42-L64", Some(42), None, Some(64)),
            ("src/main.ts:42-42", "", Some(42), None, None),
        ] {
            assert_eq!(
                split_file_path_position(path, hash),
                at("src/main.ts", line, column, end_line),
                "{path}{hash}"
            );
        }
    }

    // fileLinks.test.ts:189
    #[test]
    fn labels_files() {
        for (file, label) in [
            (
                at("/repo/src/http.ts", Some(42), Some(7), None),
                "http.ts · L42:C7",
            ),
            (
                at("/repo/src/http.ts", Some(42), None, Some(64)),
                "http.ts · L42–64",
            ),
            // macOS file names can be NFD (decomposed Hangul jamo); the label composes them.
            (
                at(
                    "/repo/\u{1109}\u{1175}\u{110b}\u{1161}\u{11ab}",
                    None,
                    None,
                    None,
                ),
                "\u{c2dc}\u{c548}",
            ),
        ] {
            assert_eq!(file_link_label(&file, &HashMap::new()), label);
        }
    }

    // fileLinks.test.ts:199
    #[test]
    fn composes_an_nfd_parent_folder_suffix() {
        let path = "/repo/\u{1109}\u{1175}\u{110b}\u{1161}\u{11ab}/a.txt".to_owned();
        let suffixes =
            build_file_link_parent_suffix_by_path(&[path.clone(), "/repo/other/a.txt".to_owned()]);
        assert_eq!(
            file_link_label(&at(&path, None, None, None), &suffixes),
            "a.txt · repo/\u{c2dc}\u{c548}"
        );
    }
}
