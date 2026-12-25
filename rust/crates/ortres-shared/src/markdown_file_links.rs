//! The files message links and inline code name, from `packages/shared/src/markdownLinks.ts`.

use std::sync::LazyLock;

use ortres_paths::{
    is_absolute_path, is_network_path, is_windows_absolute_path,
    strip_slash_prefixed_windows_drive, workspace_relative_file_path,
};
use regex::Regex;

use crate::codex_file_citations::{
    POSIX_FILE_ROOT_PREFIXES, has_file_extension, has_position_suffix, has_relative_prefix,
    is_extensionless_file_name, markdown_file_link_parts, normalize_markdown_link_destination,
    safe_decode_uri_component, split_markdown_link_search_and_hash, strip_position_suffix,
};
use crate::file_links::{
    FilePathPosition, parse_file_url_href, split_file_path_position, without_position_suffix,
};
use crate::js_text::{is_js_space, js_trim};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilePosition {
    pub path: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

fn number(text: &str) -> Option<u32> {
    text.parse().ok().filter(|value| *value > 0)
}

/// `7`, `7:3` or `7-9`; the end of a range is not where an editor opens.
fn position(text: &str) -> (Option<u32>, Option<u32>) {
    match text.split_once(':') {
        Some((line, column)) => (number(line), number(column)),
        None => (number(text.split('-').next().unwrap_or(text)), None),
    }
}

/// `#L7`, `#L7C3` or `#L7-L9`.
fn hash_position(hash: &str) -> Option<(Option<u32>, Option<u32>)> {
    let upper = hash.to_ascii_uppercase();
    let rest = upper.strip_prefix("#L")?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if let Some((line, column)) = rest.split_once('C') {
        return (digits(line) && digits(column)).then(|| (number(line), number(column)));
    }
    let (line, end) = match rest.split_once('-') {
        Some((line, end)) => (line, end.strip_prefix('L').unwrap_or(end)),
        None => (rest, rest),
    };
    (digits(line) && digits(end)).then(|| (number(line), None))
}

/// `parseMarkdownFileLink`
pub fn parse_markdown_file_link(href: &str) -> Option<FilePosition> {
    let (authored, hash) = markdown_file_link_parts(href)?;
    let path = strip_position_suffix(&authored);
    let (line, column) = match authored.get(path.len() + 1..) {
        Some(suffix) => {
            // `strip_position_suffix` takes only the last number of `:7:3`.
            let before = strip_position_suffix(path);
            match path.get(before.len() + 1..) {
                Some(line) if !line.contains('-') && !suffix.contains('-') => {
                    return Some(FilePosition {
                        path: before.to_owned(),
                        line: number(line),
                        column: number(suffix),
                    });
                }
                _ => position(suffix),
            }
        }
        None => hash_position(&hash).unwrap_or_default(),
    };
    Some(FilePosition {
        path: path.to_owned(),
        line,
        column,
    })
}

/// One of `absoluteFilePathMatches`; `index` is a byte index into the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbsoluteFilePathMatch {
    pub index: usize,
    pub path: String,
}

/// `source` without the punctuation that ends its sentence or closes what surrounds it.
fn trimmed_prose_path(source: &str) -> &str {
    let balance = |open: char, close: char| {
        source.chars().fold(0_i64, |depth, character| {
            depth + i64::from(character == open) - i64::from(character == close)
        })
    };
    let mut parentheses = balance('(', ')');
    let mut brackets = balance('[', ']');
    source.trim_end_matches(|character| match character {
        ')' if parentheses < 0 => {
            parentheses += 1;
            true
        }
        ']' if brackets < 0 => {
            brackets += 1;
            true
        }
        character => ".,;!?:".contains(character),
    })
}

fn is_prose_file_path(path: &str) -> bool {
    let has_position = has_position_suffix(path);
    let is_rooted = POSIX_FILE_ROOT_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix));
    // Prose ends a path at whitespace, so `/Users/me/Library/Application Support/...` must not link.
    let basename = path.rsplit('/').next().unwrap_or(path);
    (is_rooted || has_position)
        && (has_position || has_file_extension(basename) || is_extensionless_file_name(basename))
        && parse_markdown_file_link(path).is_some()
}

/// `absoluteFilePathMatches`: bare prose paths need a filesystem root or a position, so
/// `/api/users.json` stays a route, and a file-shaped last segment.
pub fn absolute_file_path_matches(text: &str) -> Vec<AbsoluteFilePathMatch> {
    let ends_path = |character: char| is_js_space(character) || "<>\"'`".contains(character);
    let mut matches = Vec::new();
    let mut index = 0;
    let mut previous: Option<char> = None;
    let mut rest = text;
    while let Some(character) = rest.chars().next() {
        let opens = previous.is_none_or(|before| is_js_space(before) || "([\"'".contains(before));
        let length = if character == '/' && opens {
            rest.find(ends_path).unwrap_or(rest.len())
        } else {
            1
        };
        let mut taken = character.len_utf8();
        if length > 1 {
            let source = &rest[..length];
            taken = length;
            let path = trimmed_prose_path(source);
            // Trimming `/tmp/a/....` to `/tmp/a/` would hide its elided segment.
            let is_elided = path.ends_with('/') && source[path.len()..].starts_with("...");
            if !is_elided && is_prose_file_path(path) {
                matches.push(AbsoluteFilePathMatch {
                    index,
                    path: path.to_owned(),
                });
            }
        }
        let (consumed, after) = rest.split_at(taken);
        index += consumed.len();
        previous = consumed.chars().next_back();
        rest = after;
    }
    matches
}

fn is_windows_style(path: &str) -> bool {
    is_windows_absolute_path(path)
}

fn join(base: &str, next: &str) -> String {
    let base_end = base.trim_end_matches(['\\', '/']);
    if is_windows_style(base) {
        format!("{base_end}\\{}", next.replace('/', "\\"))
    } else {
        format!("{base_end}/{}", next.trim_start_matches('/'))
    }
}

/// `inferHomeFromCwd`
fn home_of(folder: &str) -> Option<&str> {
    let (prefix, rest) = if is_windows_style(folder) {
        let users = folder.get(3..)?.get(..5)?;
        if !users.eq_ignore_ascii_case("users") {
            return None;
        }
        folder.split_at_checked(9)?
    } else {
        ["/Users/", "/home/"].iter().find_map(|root| {
            folder
                .starts_with(root)
                .then(|| folder.split_at(root.len()))
        })?
    };
    let name = rest.find(['\\', '/']).unwrap_or(rest.len());
    (name > 0).then(|| &folder[..prefix.len() + name])
}

/// The file as an absolute path on the server's computer. `None` for a link that names no file,
/// and for a relative one while the workspace folder is unknown.
pub fn resolve_markdown_file_link(href: &str, workspace: Option<&str>) -> Option<FilePosition> {
    let mut link = parse_markdown_file_link(href)?;
    if is_absolute_path(&link.path) && !has_relative_prefix(&link.path) {
        // Opening a network path makes Windows sign in to its host with the user's credentials,
        // so only the project's own share is a file link.
        let foreign = is_network_path(&link.path)
            && workspace_relative_file_path(&link.path, workspace).is_none();
        return (!foreign).then_some(link);
    }
    let workspace = workspace?;
    link.path = match link.path.strip_prefix("~/") {
        Some(rest) => join(home_of(workspace)?, rest),
        None => {
            let mut rest = link.path.as_str();
            while let Some(shorter) = rest.strip_prefix("./") {
                rest = shorter;
            }
            join(workspace, rest)
        }
    };
    Some(link)
}

/// `markdownDestinationHostPath`: the decoded path a markdown destination names on the host,
/// before any workspace resolution, or nothing for a `file:` URL that does not parse.
pub fn markdown_destination_host_path(source: &str) -> Option<String> {
    let path = if has_file_scheme(source) {
        parse_file_url_href(source, None)?.path
    } else {
        split_markdown_link_search_and_hash(source).0.to_owned()
    };
    let decoded = safe_decode_uri_component(&path);
    Some(strip_slash_prefixed_windows_drive(&decoded).to_owned())
}

fn has_file_scheme(source: &str) -> bool {
    source
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
}

/// Whether `classifyMarkdownImageSource` finds a `WorkspaceFile`: a file on the environment's
/// host, not a URL a client loads itself or a source it blocks.
pub fn is_workspace_file_image_source(value: &str, workspace: Option<&str>) -> bool {
    let source = normalize_markdown_link_destination(value);
    if source.is_empty() || source.starts_with(['#', '?']) || matches(&DIRECT_IMAGE_SOURCE, source)
    {
        return false;
    }
    let Some(path) = markdown_destination_host_path(source) else {
        return false;
    };
    if has_file_scheme(source) || is_absolute_path(&path) {
        // Rendering is not a click, so a network path loads only from the project's own share.
        return !is_foreign_network_path(&path, workspace);
    }
    !path.is_empty()
        && !matches(&URI_SCHEME, &path)
        && !path.starts_with("~/")
        && !path.starts_with("~\\")
        && workspace.is_some_and(|workspace| !workspace.is_empty())
}

fn is_foreign_network_path(path: &str, workspace: Option<&str>) -> bool {
    is_network_path(path) && workspace_relative_file_path(path, workspace).is_none()
}

/// `parseMarkdownFileLink`, with the last line of a range.
fn parse_file_link(href: &str) -> Option<FilePathPosition> {
    let (path, hash) = markdown_file_link_parts(href)?;
    Some(split_file_path_position(&path, &hash))
}

/// The `position` of `resolveMarkdownFileLink`. Unlike [`resolve_markdown_file_link`] it keeps a
/// `~/` path whose home folder is unknown, which is a file but cannot be opened.
pub fn markdown_file_link_position(
    href: &str,
    workspace: Option<&str>,
) -> Option<FilePathPosition> {
    let workspace = workspace.filter(|workspace| !workspace.is_empty());
    let link = parse_file_link(href)?;
    if link.path.starts_with("~/") && home_of(workspace?).is_none() {
        return Some(link);
    }
    let path = resolve_markdown_file_link(href, workspace)?.path;
    Some(FilePathPosition { path, ..link })
}

/// `isMarkdownFileLinkLabel`
pub fn is_markdown_file_link_label(label: &str, href: &str) -> bool {
    let Some(destination) = parse_file_link(href) else {
        return false;
    };
    let normalize = |path: &str| {
        let path = path.replace('\\', "/");
        path.strip_prefix("./")
            .unwrap_or(&path)
            .trim_end_matches('/')
            .to_owned()
    };
    let shown = split_file_path_position(js_trim(label), "");
    let differs =
        |shown: Option<u64>, destination: Option<u64>| shown.is_some() && shown != destination;
    if differs(shown.line, destination.line)
        || differs(shown.column, destination.column)
        || differs(shown.end_line, destination.end_line)
    {
        return false;
    }
    let mut label_path = normalize(&shown.path);
    let mut destination_path = normalize(&destination.path);
    if label_path.is_empty() {
        return true;
    }
    if is_windows_absolute_path(&destination.path) {
        label_path = label_path.to_lowercase();
        destination_path = destination_path.to_lowercase();
    }
    destination_path == label_path || destination_path.ends_with(&format!("/{label_path}"))
}

type Pattern = LazyLock<Option<Regex>>;

static DIRECT_IMAGE_SOURCE: Pattern =
    LazyLock::new(|| Regex::new(r"^(?i:https?:|data:|blob:|//)").ok());
static URI_SCHEME: Pattern = LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9+.-]*:").ok());
static PATH_WORD: Pattern = LazyLock::new(|| Regex::new(r"^[\p{L}\p{M}\p{N}._$+@()\[\]-]+$").ok());
static COMMAND_FLAG: Pattern = LazyLock::new(|| Regex::new(r"^-+\p{L}").ok());
// Agents shorten long paths with a `...` or `…` segment, which no file chip can open.
static ELIDED_SEGMENT: Pattern =
    LazyLock::new(|| Regex::new(r"(?:^|[\\/])(?:\.{3,}|\u{2026})(?:[\\/]|$)").ok());
static ANY_FILE_EXTENSION: Pattern = LazyLock::new(|| Regex::new(r"\.[^./\\]+$").ok());
static VERSION_SUFFIX: Pattern = LazyLock::new(|| Regex::new(r"[0-9]\.[0-9][^.]*$").ok());
static NUMERIC_DOTTED: Pattern = LazyLock::new(|| Regex::new(r"^[0-9]+(?:\.[0-9]+)+$").ok());

fn matches(pattern: &Pattern, text: &str) -> bool {
    pattern
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text))
}

const SEPARATORS: [char; 2] = ['\\', '/'];

fn spaced_path_root(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let length = match bytes {
        [b'/', ..] => 1,
        [b'~', b'/', ..] => 2,
        [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic() => 3,
        _ => return None,
    };
    text.get(..length)
}

/// Inline code with spaces is a file only when it is absolute and every word is a plain name:
/// `/Users/me/Mobile Documents/a - b.md` is, `/usr/bin/python3 -m venv .venv` (a flag) is not.
/// A space only in the last segment reads as a command (`/usr/local/bin/node server.js`), so it
/// must sit under a user root, and nothing after a bin folder counts.
fn is_spaced_absolute_file_path(text: &str) -> bool {
    let Some(root) = spaced_path_root(text) else {
        return false;
    };
    let body = without_position_suffix(&text[root.len()..]);
    let segments = body.strip_suffix(SEPARATORS).unwrap_or(body);
    let is_name = |segment: &str| {
        segment.split(' ').enumerate().all(|(index, word)| {
            matches(&PATH_WORD, word) && (index == 0 || !matches(&COMMAND_FLAG, word))
        })
    };
    if !segments.split(SEPARATORS).all(is_name) {
        return false;
    }
    let Some(first_space) = body.find(' ') else {
        return false;
    };
    let (before_space, after_space) = body.split_at(first_space);
    let mut folders: Vec<&str> = before_space.split(SEPARATORS).collect();
    folders.pop();
    if folders
        .iter()
        .any(|folder| matches!(*folder, "bin" | "sbin"))
    {
        return false;
    }
    let is_under_user_root = ["Users", "home"].iter().any(|name| {
        body.strip_prefix(name)
            .is_some_and(|rest| rest.starts_with(SEPARATORS))
    });
    if !after_space.contains(SEPARATORS) && root == "/" && !is_under_user_root {
        return false;
    }
    if body.ends_with(SEPARATORS) {
        return true;
    }
    let basename = body.rsplit(SEPARATORS).next().unwrap_or(body);
    has_file_extension(basename) || is_extensionless_file_name(basename)
}

const GENERIC_HOSTNAME_TLDS: [&str; 24] = [
    "com", "net", "org", "io", "dev", "app", "ai", "co", "edu", "gov", "mil", "info", "biz", "xyz",
    "me", "tv", "gg", "chat", "cloud", "site", "online", "tech", "store", "link",
];

// C++ sources end in `.cc`, so `allocator.cc:217` names a file, not a host and port.
const COUNTRY_HOSTNAME_TLDS: [&str; 32] = [
    "uk", "de", "fr", "nl", "se", "no", "fi", "dk", "pl", "ch", "at", "be", "es", "it", "pt", "eu",
    "us", "ca", "au", "nz", "jp", "kr", "cn", "br", "ru", "mx", "ie", "cz", "tr", "sg", "hk", "cc",
];

fn looks_like_hostname(segment: &str, has_position: bool) -> bool {
    if segment.starts_with('.') {
        return false;
    }
    let lowered = segment.to_lowercase();
    if lowered == "localhost" || matches(&NUMERIC_DOTTED, segment) {
        return true;
    }
    let Some((_, last_label)) = lowered.rsplit_once('.') else {
        return false;
    };
    GENERIC_HOSTNAME_TLDS.contains(&last_label)
        || (!has_position && COUNTRY_HOSTNAME_TLDS.contains(&last_label))
}

/// `inlineCodeFilePathCandidate`: the path inline code names, or nothing when it reads as code.
pub fn inline_code_file_path_candidate(code_text: &str) -> Option<String> {
    let trimmed = js_trim(code_text);
    if trimmed.is_empty() || trimmed.contains('`') {
        return None;
    }
    if trimmed.contains(is_js_space) && !is_spaced_absolute_file_path(trimmed) {
        return None;
    }

    let candidate = if is_windows_absolute_path(trimmed) {
        trimmed.to_owned()
    } else {
        trimmed.replace('\\', "/")
    };
    let without_position = without_position_suffix(&candidate);
    let has_position = without_position.len() < candidate.len();
    if (!has_position && !candidate.contains(SEPARATORS))
        || matches(&ELIDED_SEGMENT, without_position)
    {
        return None;
    }
    if has_relative_prefix(&candidate) || is_absolute_path(&candidate) {
        return Some(candidate);
    }

    // Markdown destinations accept `patches/`. Inline code still needs a file-shaped final
    // segment, so a trailing slash stays plain code.
    if without_position.ends_with('/') {
        return None;
    }
    let first_segment = without_position.split('/').next().unwrap_or_default();
    let basename = without_position
        .trim_end_matches(SEPARATORS)
        .rsplit(SEPARATORS)
        .next()
        .unwrap_or_default();
    if looks_like_hostname(first_segment, has_position) || matches(&VERSION_SUFFIX, basename) {
        return None;
    }
    // A `:line` suffix alone does not make `I/W217:220` a file reference.
    let is_file = has_file_extension(basename)
        || is_extensionless_file_name(basename)
        || (has_position
            && (!without_position.contains('/') || matches(&ANY_FILE_EXTENSION, basename)));
    is_file.then_some(candidate)
}

static FENCED_CODE_SEGMENT: Pattern = LazyLock::new(|| Regex::new(r"(?s)```.*?(?:```|$)").ok());
static INLINE_CODE_SPAN: Pattern = LazyLock::new(|| Regex::new(r"`([^`\n]+)`").ok());

/// `extractInlineCodeSpans`
pub fn extract_inline_code_spans(text: &str) -> Vec<String> {
    let (Some(fence), Some(span)) = (&*FENCED_CODE_SEGMENT, &*INLINE_CODE_SPAN) else {
        return Vec::new();
    };
    fence
        .split(text)
        .flat_map(|segment| span.captures_iter(segment))
        .filter_map(|found| found.get(1))
        .map(|code| js_trim(code.as_str()))
        .filter(|code| !code.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Finds where a run ends, and answers every start inside the last run without scanning again,
/// which keeps link scanning linear.
struct RunEndFinder<'a> {
    markdown: &'a str,
    ends: fn(&str, usize) -> usize,
    last: Option<(usize, usize)>,
}

impl<'a> RunEndFinder<'a> {
    fn new(markdown: &'a str, ends: fn(&str, usize) -> usize) -> Self {
        Self {
            markdown,
            ends,
            last: None,
        }
    }

    fn end(&mut self, start: usize) -> usize {
        if let Some((from, to)) = self.last
            && (from..=to).contains(&start)
        {
            return to;
        }
        let end = (self.ends)(self.markdown, start);
        self.last = Some((start, end));
        end
    }
}

/// Whether a line break at `index` starts a blank line (`/\n[ \t\r]*\n/`).
fn is_blank_line_at(markdown: &str, index: usize) -> bool {
    markdown[index..]
        .strip_prefix('\n')
        .is_some_and(|rest| rest.trim_start_matches([' ', '\t', '\r']).starts_with('\n'))
}

/// The first character after `start` that `stops` accepts, or the blank line before it. A blank
/// line ends the paragraph, so no part of a link's tail runs past one.
fn paragraph_run_end(markdown: &str, start: usize, stops: impl Fn(char) -> bool) -> usize {
    markdown
        .get(start..)
        .unwrap_or_default()
        .char_indices()
        .map(|(offset, character)| (start + offset, character))
        .find(|(index, character)| stops(*character) || is_blank_line_at(markdown, *index))
        .map_or(markdown.len(), |(index, _)| index)
}

fn run_end(markdown: &str, start: usize, stops: impl Fn(char) -> bool) -> usize {
    markdown
        .get(start..)
        .and_then(|rest| rest.find(stops))
        .map_or(markdown.len(), |offset| start + offset)
}

fn paragraph_whitespace_end(markdown: &str, start: usize) -> usize {
    paragraph_run_end(markdown, start, |character| !is_js_space(character))
}

fn byte_at(markdown: &str, index: usize) -> Option<u8> {
    markdown.as_bytes().get(index).copied()
}

/// Reads the optional title and closing parenthesis after a link's destination.
struct LinkTailScanner<'a> {
    markdown: &'a str,
    whitespace: RunEndFinder<'a>,
    double_quote: RunEndFinder<'a>,
    single_quote: RunEndFinder<'a>,
    title_whitespace: RunEndFinder<'a>,
}

impl<'a> LinkTailScanner<'a> {
    fn new(markdown: &'a str) -> Self {
        Self {
            markdown,
            whitespace: RunEndFinder::new(markdown, paragraph_whitespace_end),
            double_quote: RunEndFinder::new(markdown, |markdown, start| {
                paragraph_run_end(markdown, start, |character| character == '"')
            }),
            single_quote: RunEndFinder::new(markdown, |markdown, start| {
                paragraph_run_end(markdown, start, |character| character == '\'')
            }),
            title_whitespace: RunEndFinder::new(markdown, paragraph_whitespace_end),
        }
    }

    fn end(&mut self, start: usize) -> Option<usize> {
        let end = self.whitespace.end(start);
        let quote = byte_at(self.markdown, end)?;
        if quote == b')' {
            return Some(end + 1);
        }
        if end == start {
            return None;
        }
        let quote_end = match quote {
            b'"' => self.double_quote.end(end + 1),
            b'\'' => self.single_quote.end(end + 1),
            _ => return None,
        };
        if byte_at(self.markdown, quote_end) != Some(quote) {
            return None;
        }
        let close = self.title_whitespace.end(quote_end + 1);
        (byte_at(self.markdown, close) == Some(b')')).then_some(close + 1)
    }
}

/// micromark's own nesting limit. It also keeps link scanning linear: a scan only runs past
/// another link's opening parenthesis while that parenthesis counts toward this depth.
const MAX_BARE_DESTINATION_PAREN_DEPTH: usize = 32;

fn bare_destination_end(markdown: &str, start: usize) -> Option<usize> {
    let ends = |character: char| is_js_space(character) || matches!(character, '(' | ')' | '\\');
    let mut depth = 0;
    let mut from = start;
    loop {
        let index = run_end(markdown, from, ends);
        from = index + 1;
        match byte_at(markdown, index) {
            Some(b'\\') => {
                if matches!(byte_at(markdown, index + 1), Some(b'(' | b')' | b'\\')) {
                    from = index + 2;
                }
            }
            Some(b'(') if depth == MAX_BARE_DESTINATION_PAREN_DEPTH => return None,
            Some(b'(') => depth += 1,
            Some(b')') if depth > 0 => depth -= 1,
            _ => return (depth == 0).then_some(index),
        }
    }
}

struct LinkDestination {
    href: std::ops::Range<usize>,
    end: usize,
}

struct LinkDestinationScanner<'a> {
    markdown: &'a str,
    whitespace: RunEndFinder<'a>,
    angle: RunEndFinder<'a>,
    // Separate caches keep scans moving forward when angle destinations fall back to bare ones.
    angle_tail: LinkTailScanner<'a>,
    bare_tail: LinkTailScanner<'a>,
}

impl<'a> LinkDestinationScanner<'a> {
    fn new(markdown: &'a str) -> Self {
        Self {
            markdown,
            whitespace: RunEndFinder::new(markdown, |markdown, start| {
                run_end(markdown, start, |character| !is_js_space(character))
            }),
            angle: RunEndFinder::new(markdown, |markdown, start| {
                run_end(markdown, start, |character| matches!(character, '>' | '\n'))
            }),
            angle_tail: LinkTailScanner::new(markdown),
            bare_tail: LinkTailScanner::new(markdown),
        }
    }

    fn scan(&mut self, start: usize) -> Option<LinkDestination> {
        if byte_at(self.markdown, start) != Some(b'(') {
            return None;
        }
        let href_start = self.whitespace.end(start + 1);
        if byte_at(self.markdown, href_start) == Some(b'<') {
            let href_end = self.angle.end(href_start + 1);
            if href_end > href_start + 1
                && byte_at(self.markdown, href_end) == Some(b'>')
                && let Some(end) = self.angle_tail.end(href_end + 1)
            {
                return Some(LinkDestination {
                    href: href_start + 1..href_end,
                    end,
                });
            }
        }
        let href_end = bare_destination_end(self.markdown, href_start)?;
        let end = self.bare_tail.end(href_end)?;
        Some(LinkDestination {
            href: href_start..href_end,
            end,
        })
    }
}

/// `extractMarkdownLinkHrefs`. Labels may nest balanced brackets (`[the [docs] guide](...)`), and
/// the composer escapes them (`[\[id\].tsx](...)`), so `\[` and `\]` never count. A blank line
/// ends the paragraph and its labels.
pub fn extract_markdown_link_hrefs(markdown: &str) -> Vec<String> {
    let mut hrefs = Vec::new();
    let mut destinations = LinkDestinationScanner::new(markdown);
    let mut open_brackets = 0_usize;
    let mut index = 0;
    while let Some(character) = markdown.get(index..).and_then(|rest| rest.chars().next()) {
        index += character.len_utf8();
        match character {
            '\\' => {
                let escaped = markdown[index..].chars().next();
                index += escaped.map_or(0, char::len_utf8);
            }
            '\n' if is_blank_line_at(markdown, index - 1) => open_brackets = 0,
            '[' => open_brackets += 1,
            ']' if open_brackets > 0 => {
                open_brackets -= 1;
                let Some(destination) = destinations.scan(index) else {
                    continue;
                };
                // A link cannot contain a link, so the brackets still open around it become text.
                open_brackets = 0;
                index = destination.end;
                let href = js_trim(&markdown[destination.href]);
                if !href.is_empty() {
                    hrefs.push(href.to_owned());
                }
            }
            _ => {}
        }
    }
    hrefs
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn target(href: &str, workspace: Option<&str>) -> Option<String> {
        let link = resolve_markdown_file_link(href, workspace)?;
        let mut out = link.path;
        for part in [link.line, link.column].into_iter().flatten() {
            out.push_str(&format!(":{part}"));
        }
        Some(out)
    }

    #[test]
    fn reads_positions_from_suffixes_and_anchors() {
        for (href, path, line, column) in [
            ("Makefile", "Makefile", None, None),
            ("Dockerfile:8", "Dockerfile", Some(8), None),
            (
                "/repo/src/http.ts:42-64",
                "/repo/src/http.ts",
                Some(42),
                None,
            ),
            (
                "/repo/src/http.ts#L42-L64",
                "/repo/src/http.ts",
                Some(42),
                None,
            ),
            (
                "/Users/j/p/main.ts#L42C7",
                "/Users/j/p/main.ts",
                Some(42),
                Some(7),
            ),
            (
                "/Users/j/p/main.ts:42:7",
                "/Users/j/p/main.ts",
                Some(42),
                Some(7),
            ),
            ("C:%5Crepo%5Cimage.png", "C:\\repo\\image.png", None, None),
            (
                "</D:/P/t3code/Chat.tsx:1>",
                "D:/P/t3code/Chat.tsx",
                Some(1),
                None,
            ),
            ("file://localhost/home/me/n.md", "/home/me/n.md", None, None),
            (
                "pastexam/線性代數/exam_易志偉.pdf",
                "pastexam/線性代數/exam_易志偉.pdf",
                None,
                None,
            ),
        ] {
            let link = parse_markdown_file_link(href).expect(href);
            assert_eq!(
                (&*link.path, link.line, link.column),
                (path, line, column),
                "{href}"
            );
        }
    }

    #[test]
    fn leaves_what_names_no_file() {
        for href in [
            "https://example.com/docs",
            "/chat/settings#L3",
            "TODO:12",
            "patches",
            "me@example.com",
            "foo(bar)",
            "$HOME",
            "/tmp/claude-1000/...",
            "/tmp/claude-1000/....:12",
            "\\foo.ts",
            "//cdn.example.com/clip.mp4",
            "mailto:me@example.com",
            "#top",
        ] {
            assert_eq!(parse_markdown_file_link(href), None, "{href}");
        }
    }

    #[test]
    fn resolves_against_the_workspace() {
        let windows = Some("C:\\repo");
        let posix = Some("/Users/julius/project");
        for (href, workspace, expected) in [
            ("src/Example.cs", windows, Some("C:\\repo\\src\\Example.cs")),
            (
                "src\\Example.cs:3",
                windows,
                Some("C:\\repo\\src\\Example.cs:3"),
            ),
            (
                "src%5CExample.cs",
                windows,
                Some("C:\\repo\\src\\Example.cs"),
            ),
            ("patches/", posix, Some("/Users/julius/project/patches/")),
            (
                "./foo%5Cbar.ts",
                posix,
                Some("/Users/julius/project/foo\\bar.ts"),
            ),
            (
                "script.ts:10",
                posix,
                Some("/Users/julius/project/script.ts:10"),
            ),
            ("~/notes.md", posix, Some("/Users/julius/notes.md")),
            (
                "~/notes.md",
                Some("C:\\Users\\me\\repo"),
                Some("C:\\Users\\me\\notes.md"),
            ),
            ("src/a.ts", None, None),
            ("/D:/P/Open.tsx#L69", None, Some("D:/P/Open.tsx:69")),
            (
                "file:///Users/j/file%2520name.md",
                None,
                Some("/Users/j/file%20name.md"),
            ),
            (
                "file:///c%3A/Users/x/shot.png",
                None,
                Some("c:/Users/x/shot.png"),
            ),
        ] {
            assert_eq!(target(href, workspace).as_deref(), expected, "{href}");
        }
    }

    #[test]
    fn links_a_network_path_only_inside_the_projects_share() {
        let share = Some("\\\\server\\share");
        assert_eq!(
            target("file://server/share/image.svg", share).as_deref(),
            Some("\\\\server\\share\\image.svg")
        );
        for href in ["file://attacker.test/s/x.ts", "\\\\attacker.test\\s\\x.ts"] {
            assert_eq!(target(href, share), None, "{href}");
        }
    }

    // markdownLinks.test.ts:14
    #[test]
    fn tells_a_file_name_label_from_a_description() {
        for (label, href, expected) in [
            ("validates the input", "/repo/src/example.ts:12", false),
            ("example.ts:12", "/repo/src/example.ts:12", true),
            ("example.ts:99", "/repo/src/example.ts:12", false),
            ("example.ts:12-20", "/repo/src/example.ts:12-20", true),
            ("example.ts:12-20", "/repo/src/example.ts:12", false),
            ("SRC/Example.ts", "C:\\repo\\src\\example.ts", true),
            ("ample.ts", "/repo/src/example.ts", false),
            (" ", "/repo/src/example.ts", true),
            ("example.ts", "https://example.com", false),
        ] {
            assert_eq!(
                is_markdown_file_link_label(label, href),
                expected,
                "{label} {href}"
            );
        }
    }

    // markdownLinks.test.ts:27
    #[test]
    fn distinguishes_file_paths_from_code_and_hostnames() {
        const LONG: &str = "/Users/me/Library/CloudStorage/OneDrive-Org/Alex/Partners/Acme/Finance Use Cases/working/2026-11-16 message - draft.md";
        for (source, candidate) in [
            ("src\\main.ts", Some("src/main.ts")),
            ("allocator.cc:217", Some("allocator.cc:217")),
            ("src/http.ts:42-64", Some("src/http.ts:42-64")),
            ("http.ts:42-64", Some("http.ts:42-64")),
            ("origin/main", None),
            ("z-ai/glm-5.3", None),
            ("share/man/ls.1", Some("share/man/ls.1")),
            ("docker/Dockerfile", Some("docker/Dockerfile")),
            ("src/main.ts/", None),
            ("./patches/", Some("./patches/")),
            ("/tmp/claude-1000/...", None),
            ("/tmp/claude-1000/...:12", None),
            ("/tmp/.../scratchpad/notes.md", None),
            ("~/projects/…/notes.md", None),
            ("src/.../main.ts", None),
            ("I/W217:220", None),
            ("bin/run:12", None),
            ("docs/README:12", Some("docs/README:12")),
            ("./bin/run:12", Some("./bin/run:12")),
            ("src/資料.備份:12", Some("src/資料.備份:12")),
            ("src/foo.c++:12", Some("src/foo.c++:12")),
            (
                "/Users/me/Path Test/notes with spaces.md",
                Some("/Users/me/Path Test/notes with spaces.md"),
            ),
            (
                "~/Library/Mobile Documents/notes.md",
                Some("~/Library/Mobile Documents/notes.md"),
            ),
            (LONG, Some(LONG)),
            ("cd /tmp && ls", None),
            ("/usr/bin/python3 -m venv .venv", None),
            ("/usr/local/bin/node server.js", None),
            ("/usr/bin/env python3 foo.py", None),
            ("/opt/homebrew/bin/python3 manage.py", None),
            ("/bin/echo hello world.txt", None),
            ("~/bin/run tests.sh", None),
            (
                "/Users/me/notes with spaces.md",
                Some("/Users/me/notes with spaces.md"),
            ),
            // Not in the TypeScript test.
            ("/Users/me/a b.md:7:3", Some("/Users/me/a b.md:7:3")),
            ("/srv/My Folder/", Some("/srv/My Folder/")),
            ("example.com/a.ts", None),
            ("example.de/a.ts", None),
            ("localhost:3000", None),
            ("127.0.0.1:80", None),
            ("", None),
        ] {
            assert_eq!(
                inline_code_file_path_candidate(source).as_deref(),
                candidate,
                "{source}"
            );
        }
    }

    #[test]
    fn reads_inline_code_outside_fences() {
        assert_eq!(
            extract_inline_code_spans("`a` x\n```\n`b`\n```\n` c ` ` ` `d\ne`\n```\n`f`"),
            ["a", "c"]
        );
    }

    fn assert_hrefs(markdown: &str, hrefs: &[&str]) {
        assert_eq!(extract_markdown_link_hrefs(markdown), hrefs, "{markdown}");
    }

    // markdownLinks.test.ts:221
    #[test]
    fn extracts_links_from_incomplete_and_nested_text() {
        assert_hrefs(&"[".repeat(32_000), &[]);
        assert_hrefs("[a](<foo)bar> invalid [b](ok)", &["<foo", "ok"]);
        assert_hrefs("[[[nested](src/main.ts) [unfinished", &["src/main.ts"]);
        assert_hrefs(
            "See [the [docs] guide](docs/guide.md) and [[1]](src/a.ts)",
            &["docs/guide.md", "src/a.ts"],
        );
        assert_hrefs("[a [b](x) [c \\[d](y) [e\\]](z)", &["x", "y", "z"]);
        assert_hrefs("[a [b]\n\nc](src/a.ts) [outer [inner]()](src/b.ts)", &[]);
        let link = crate::composer_trigger::serialize_composer_file_link("pages/posts/[id].tsx");
        assert_hrefs(&format!("See {link} now"), &["pages/posts/%5Bid%5D.tsx"]);
        // Not in the TypeScript test.
        assert_hrefs("[é\\é](a.ts) \\", &["a.ts"]);
    }

    // markdownLinks.test.ts:234
    #[test]
    fn keeps_balanced_parentheses_in_a_destination_like_the_parser() {
        assert_hrefs(
            "[a](/x/app/(a)/page.tsx) [b](/x/app/(b)/page.tsx)",
            &["/x/app/(a)/page.tsx", "/x/app/(b)/page.tsx"],
        );
        assert_hrefs("[a](/tmp/a(1).txt \"title\") after", &["/tmp/a(1).txt"]);
        assert_hrefs(
            "[a](a.ts \"it's a title\") [b](b.ts 'a \"quoted\" title') [c](ok)",
            &["a.ts", "b.ts", "ok"],
        );
        assert_hrefs("[a](a.ts \"mixed') [b](b.ts)", &["b.ts"]);
        assert_hrefs("[a](a.ts \"it's\n\n[b](lib/a.ts)\")", &["lib/a.ts"]);
        assert_hrefs("[a](a(b(c))d) [b](ok)", &["a(b(c))d", "ok"]);
        assert_hrefs("[a](x\\)y) [b](x\\(y)", &["x\\)y", "x\\(y"]);
        assert_hrefs("[a](unclosed(paren) [b](ok)", &["ok"]);
        let nested = |depth: usize| format!("{}x{}", "(".repeat(depth), ")".repeat(depth));
        assert_hrefs(&format!("[a]({})", nested(32)), &[&nested(32)]);
        assert_hrefs(&format!("[a]({}) [b](ok)", nested(33)), &["ok"]);
    }

    #[test]
    fn keeps_the_range_and_an_unknown_home_folder() {
        let position = markdown_file_link_position("src/a.ts:4-9", Some("/repo")).unwrap();
        assert_eq!(
            (&*position.path, position.line, position.end_line),
            ("/repo/src/a.ts", Some(4), Some(9))
        );
        let path = |href: &str, workspace: Option<&str>| {
            markdown_file_link_position(href, workspace).map(|position| position.path)
        };
        assert_eq!(path("~/a.md", Some("/work")).as_deref(), Some("~/a.md"));
        assert_eq!(
            path("~/a.md", Some("/home/me/x")).as_deref(),
            Some("/home/me/a.md")
        );
        for workspace in [None, Some("")] {
            assert_eq!(path("~/a.md", workspace), None);
            assert_eq!(path("src/a.ts", workspace), None);
        }
        assert_eq!(path("https://example.com/a.ts", Some("/repo")), None);
    }

    #[test]
    fn reads_the_host_path_of_a_destination() {
        for (source, path) in [
            ("/w/a%20b.png?x#y", Some("/w/a b.png")),
            ("FILE:///w/caf%c3%a9.png#x", Some("/w/café.png")),
            ("file:///c%3A/x.png", Some("c:/x.png")),
            ("file://server/s/x.png", Some("\\\\server\\s\\x.png")),
            ("file://%", None),
            ("/w/100%.png", Some("/w/100%.png")),
        ] {
            assert_eq!(
                markdown_destination_host_path(source).as_deref(),
                path,
                "{source}"
            );
        }
    }

    // The `WorkspaceFile` answers of `classifyMarkdownImageSource`.
    #[test]
    fn tells_host_images_from_urls_and_blocked_sources() {
        let share = Some("\\\\server\\share");
        for (source, workspace, expected) in [
            ("src/a.png", Some("/repo"), true),
            ("<src/a.png>", Some("/repo"), true),
            ("src/a.png", None, false),
            ("/repo/a.png", None, true),
            ("C:/a.png", None, true),
            ("file:///repo/a.png", None, true),
            ("file://server/share/a.png", share, true),
            ("file://other/share/a.png", share, false),
            ("file://%", Some("/repo"), false),
            ("https://example.com/a.png", Some("/repo"), false),
            ("DATA:image/png;base64,AA", Some("/repo"), false),
            ("blob:x", Some("/repo"), false),
            ("//example.com/a.png", Some("/repo"), false),
            ("mailto:a", Some("/repo"), false),
            ("~/a.png", Some("/repo"), false),
            ("#a", Some("/repo"), false),
            ("?a", Some("/repo"), false),
            ("", Some("/repo"), false),
        ] {
            assert_eq!(
                is_workspace_file_image_source(source, workspace),
                expected,
                "{source}"
            );
        }
    }
}
