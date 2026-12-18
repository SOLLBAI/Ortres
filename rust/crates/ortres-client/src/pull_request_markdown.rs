//! Port of `splitPullRequestBody` from `packages/client-runtime/src/pullRequestMarkdown.ts`.
//!
//! The pull request view does not render a body as one markdown document: videos and images that
//! stand on their own line are lifted out, GitHub's before/after media tables are kept together
//! with each cell split on its own, fenced and indented code is never touched, and the body's
//! reference definitions lead each markdown piece so `[text][label]` links still resolve.
//!
//! The TS regexes are hand-written scanners here. Offsets count bytes (TS counts UTF-16 units);
//! they agree on ASCII bodies.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentMedia {
    Video,
    Image,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestBodyTableCell {
    pub header: bool,
    pub segments: Vec<PullRequestBodySegment>,
}

/// `id` is positional on purpose: the same attachment can be embedded twice in one body.
#[derive(Debug, Clone, PartialEq)]
pub enum PullRequestBodySegment {
    /// `source_offset + i` is where byte `i` of `text` sits in the body. It can be negative when
    /// `text` leads with the body's reference definitions.
    Markdown {
        id: String,
        text: String,
        source_offset: i64,
    },
    Attachment {
        id: String,
        url: String,
        media: AttachmentMedia,
    },
    Table {
        id: String,
        rows: Vec<Vec<PullRequestBodyTableCell>>,
    },
}

/// What the TS imports from outside this file.
pub trait PullRequestBodyHost {
    /// TS `isWebUrl`: `new URL(url)` parses and its protocol is `http:` or `https:`.
    fn is_web_url(&self, url: &str) -> bool;
    /// TS `sourceControlClients.mediaUrl(url)?.kind === "video"`.
    fn is_video_media_url(&self, url: &str) -> bool;
}

/// How far a `<video>` tag may reach for its closing tag. Real embeds are one to three lines,
/// and the bound keeps an unclosed tag from making each one rescan the rest of the body.
const VIDEO_TAG_MAX_LINES: usize = 8;

/// Bounded like `VIDEO_TAG_MAX_LINES`; room for a before/after table with several rows.
const TABLE_MAX_LINES: usize = 64;

/// How much text the body's definitions may add across all the segments that lead with them.
const DEFINITIONS_MAX_ADDED_LENGTH: usize = 256 * 1024;

const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "avif", "heic", "heif", "svg",
];
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "mov", "m4v", "ogv"];
const TABLE_STRUCTURE_TAGS: &[&str] = &["table", "thead", "tbody", "tfoot", "tr", "td", "th"];

// ---------------------------------------------------------------------------------------------
// JS string helpers

/// JS `\s`.
fn is_js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{FEFF}'
}

/// JS `String.prototype.trim`.
fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// JS `String.prototype.trimEnd`.
fn js_trim_end(s: &str) -> &str {
    s.trim_end_matches(is_js_space)
}

/// JS `String.prototype.trimStart`.
fn js_trim_start(s: &str) -> &str {
    s.trim_start_matches(is_js_space)
}

/// Regex `\w` without the `u`+`i` extras: `[A-Za-z0-9_]`.
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn starts_with_ci(s: &[u8], at: usize, needle: &str) -> bool {
    s.get(at..at + needle.len())
        .is_some_and(|part| part.eq_ignore_ascii_case(needle.as_bytes()))
}

fn word_byte_at(s: &[u8], at: usize) -> bool {
    s.get(at).copied().is_some_and(is_word_byte)
}

/// `needle` (case-insensitive) at `at`, not followed by a word char: `needle\b`.
fn tag_at(s: &[u8], at: usize, needle: &str) -> bool {
    starts_with_ci(s, at, needle) && !word_byte_at(s, at + needle.len())
}

/// The byte index after the run of JS spaces starting at `at`.
fn skip_js_spaces(s: &str, at: usize) -> usize {
    match s.get(at..) {
        Some(rest) => s.len() - js_trim_start(rest).len(),
        None => at,
    }
}

/// `/^(?:\r?\n)+/u` removed.
fn strip_leading_newlines(s: &str) -> &str {
    let mut rest = s;
    loop {
        if let Some(next) = rest.strip_prefix('\n') {
            rest = next;
        } else if let Some(next) = rest.strip_prefix("\r\n") {
            rest = next;
        } else {
            return rest;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Pattern scanners

/// `FENCE_PATTERN = /^\s{0,3}(`{3,}(?!`)|~{3,}(?!~))(.*)\r?$/u`: `(marker, info)`.
fn fence_match(line: &str) -> Option<(&str, &str)> {
    let mut spaces = 0;
    let mut start = line.len();
    for (at, c) in line.char_indices() {
        if !is_js_space(c) {
            start = at;
            break;
        }
        spaces += 1;
        if spaces > 3 {
            return None;
        }
    }
    let rest = line.get(start..)?;
    let marker_char = match rest.as_bytes().first() {
        Some(b'`') => b'`',
        Some(b'~') => b'~',
        _ => return None,
    };
    let marker_len = rest.bytes().take_while(|&b| b == marker_char).count();
    if marker_len < 3 {
        return None;
    }
    let (marker, info) = rest.split_at(marker_len);
    let info = info.strip_suffix('\r').unwrap_or(info);
    if info.contains(['\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    Some((marker, info))
}

/// `INDENTED_CODE_PATTERN = /^(?: {4}| {0,3}\t)/u`.
fn is_indented_code(line: &str) -> bool {
    let bytes = line.as_bytes();
    let spaces = bytes.iter().take(4).take_while(|&&b| b == b' ').count();
    spaces == 4 || bytes.get(spaces) == Some(&b'\t')
}

/// The text after `http://` or `https://`, or `None`.
fn strip_web_scheme(s: &str) -> Option<&str> {
    s.strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"))
}

/// `BARE_URL_PATTERN = /^<?(https?:\/\/\S+?)>?$/u` on a trimmed line.
fn bare_url(trimmed: &str) -> Option<&str> {
    let body = trimmed.strip_prefix('<').unwrap_or(trimmed);
    let after_scheme = strip_web_scheme(body)?;
    let scheme_len = body.len() - after_scheme.len();
    let part = match after_scheme.strip_suffix('>') {
        Some(stripped) if !stripped.is_empty() => stripped,
        _ => after_scheme,
    };
    if part.is_empty() || part.contains(is_js_space) {
        return None;
    }
    body.get(..scheme_len + part.len())
}

/// `MARKDOWN_LINK_PATTERN = /^\[[^\]]*\]\((https?:\/\/[^\s)]+)\)$/u` on a trimmed line.
fn markdown_link_url(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix('[')?;
    let close = rest.find(']')?;
    let rest = rest.get(close + 1..)?.strip_prefix('(')?;
    let url = rest.strip_suffix(')')?;
    let after_scheme = strip_web_scheme(url)?;
    if after_scheme.is_empty() || after_scheme.contains(|c: char| is_js_space(c) || c == ')') {
        return None;
    }
    Some(url)
}

/// `/\.(?:ext|...)(?:$|[?#])/iu`.
fn has_extension(url: &str, extensions: &[&str]) -> bool {
    let bytes = url.as_bytes();
    bytes.iter().enumerate().any(|(at, &b)| {
        b == b'.'
            && extensions.iter().any(|ext| {
                let after = at + 1 + ext.len();
                starts_with_ci(bytes, at + 1, ext)
                    && matches!(bytes.get(after), None | Some(b'?') | Some(b'#'))
            })
    })
}

/// `STANDALONE_VIDEO_TAG_PATTERN = /^\s*<video\b/iu`.
fn is_standalone_video_tag(line: &str) -> bool {
    tag_at(js_trim_start(line).as_bytes(), 0, "<video")
}

/// `/needle/iu.test(s)` for an ASCII needle.
fn contains_ci(s: &str, needle: &str) -> bool {
    let bytes = s.as_bytes();
    (0..bytes.len()).any(|at| starts_with_ci(bytes, at, needle))
}

/// `/needle\s*$/iu.test(s)` for an ASCII needle.
fn ends_with_ci(s: &str, needle: &str) -> bool {
    let bytes = js_trim_end(s).as_bytes();
    bytes.len() >= needle.len() && starts_with_ci(bytes, bytes.len() - needle.len(), needle)
}

/// The quoted value of `src\s*=\s*["']([^"']+)["']` read at `at`, or `None`.
fn src_value_at(text: &str, at: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    if !starts_with_ci(bytes, at, "src") {
        return None;
    }
    let at = skip_js_spaces(text, at + 3);
    if bytes.get(at) != Some(&b'=') {
        return None;
    }
    let open = skip_js_spaces(text, at + 1);
    if !matches!(bytes.get(open), Some(b'"') | Some(b'\'')) {
        return None;
    }
    let value_start = open + 1;
    let value_len = bytes
        .get(value_start..)?
        .iter()
        .position(|&b| b == b'"' || b == b'\'')?;
    if value_len == 0 {
        return None;
    }
    text.get(value_start..value_start + value_len)
}

/// `VIDEO_TAG_SRC_PATTERN = /<(?:video|source)\b[^<>]*\bsrc\s*=\s*["']([^"']+)["']/iu`.
fn video_tag_src(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    for (lt, &b) in bytes.iter().enumerate() {
        if b != b'<' {
            continue;
        }
        let name_end = if tag_at(bytes, lt + 1, "video") {
            lt + 1 + "video".len()
        } else if tag_at(bytes, lt + 1, "source") {
            lt + 1 + "source".len()
        } else {
            continue;
        };
        let region_end = bytes
            .get(name_end..)
            .and_then(|rest| rest.iter().position(|&c| c == b'<' || c == b'>'))
            .map_or(bytes.len(), |len| name_end + len);
        // `[^<>]*` is greedy, so the last `src` in the region that reads as one wins.
        let found = (name_end..region_end).rev().find_map(|at| {
            let after_non_word = at > 0 && !word_byte_at(bytes, at - 1);
            if after_non_word {
                src_value_at(text, at)
            } else {
                None
            }
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

/// `TABLE_START_PATTERN = /^\s*<table\b/iu`.
fn is_table_start(line: &str) -> bool {
    tag_at(js_trim_start(line).as_bytes(), 0, "<table")
}

/// Matches of `TABLE_OPEN_PATTERN = /<table\b/giu`.
fn count_table_opens(line: &str) -> usize {
    let bytes = line.as_bytes();
    (0..bytes.len())
        .filter(|&at| tag_at(bytes, at, "<table"))
        .count()
}

/// Matches of `TABLE_CLOSE_PATTERN = /<\/table\s*>/giu`.
fn count_table_closes(line: &str) -> usize {
    let bytes = line.as_bytes();
    (0..bytes.len())
        .filter(|&at| {
            starts_with_ci(bytes, at, "</table")
                && bytes.get(skip_js_spaces(line, at + "</table".len())) == Some(&b'>')
        })
        .count()
}

struct StructureTag<'a> {
    closing: bool,
    name: String,
    attributes: &'a str,
    start: usize,
    end: usize,
}

/// The `TABLE_STRUCTURE_TAG_PATTERN` match whose `<` is at `start`:
/// `/<(\/?)(table|thead|tbody|tfoot|tr|td|th)\b((?:[^<>"']|"[^"]*"|'[^']*')*)>/iu`.
fn structure_tag_at(html: &str, start: usize) -> Option<StructureTag<'_>> {
    let bytes = html.as_bytes();
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let mut at = start + 1;
    let closing = bytes.get(at) == Some(&b'/');
    if closing {
        at += 1;
    }
    let name_start = at;
    while word_byte_at(bytes, at) {
        at += 1;
    }
    let name = html.get(name_start..at)?.to_ascii_lowercase();
    if !TABLE_STRUCTURE_TAGS.contains(&name.as_str()) {
        return None;
    }
    let attributes_start = at;
    loop {
        match bytes.get(at)? {
            b'>' => break,
            b'<' => return None,
            &quote @ (b'"' | b'\'') => {
                let len = bytes.get(at + 1..)?.iter().position(|&b| b == quote)?;
                at += len + 2;
            }
            _ => at += 1,
        }
    }
    Some(StructureTag {
        closing,
        name,
        attributes: html.get(attributes_start..at)?,
        start,
        end: at + 1,
    })
}

/// All matches of `TABLE_STRUCTURE_TAG_PATTERN` in `html`, as `matchAll` finds them.
fn structure_tags(html: &str) -> Vec<StructureTag<'_>> {
    let mut tags = Vec::new();
    let mut at = 0;
    while let Some(len) = html
        .as_bytes()
        .get(at..)
        .and_then(|rest| rest.iter().position(|&b| b == b'<'))
    {
        let start = at + len;
        match structure_tag_at(html, start) {
            Some(tag) => {
                at = tag.end;
                tags.push(tag);
            }
            None => at = start + 1,
        }
    }
    tags
}

/// `CELL_SPAN_PATTERN = /\b(?:col|row)span\b/iu`.
fn has_cell_span(attributes: &str) -> bool {
    let bytes = attributes.as_bytes();
    (0..bytes.len()).any(|at| {
        (at == 0 || !word_byte_at(bytes, at - 1))
            && (tag_at(bytes, at, "colspan") || tag_at(bytes, at, "rowspan"))
    })
}

// ---------------------------------------------------------------------------------------------
// The port

fn attachment_from_line(
    line: &str,
    host: &impl PullRequestBodyHost,
) -> Option<(String, AttachmentMedia)> {
    let trimmed = js_trim(line);
    let url = bare_url(trimmed).or_else(|| markdown_link_url(trimmed))?;
    if !host.is_web_url(url) {
        return None;
    }
    if has_extension(url, VIDEO_EXTENSIONS) || host.is_video_media_url(url) {
        return Some((url.to_owned(), AttachmentMedia::Video));
    }
    if has_extension(url, IMAGE_EXTENSIONS) {
        return Some((url.to_owned(), AttachmentMedia::Image));
    }
    None
}

type TableRows = Vec<Vec<PullRequestBodyTableCell>>;

/// Cells of a table made only of rows and cells, or `None` when anything else is in it: a
/// caption, text between cells, a nested table. Cell contents are split on their own, so tables
/// never nest.
fn table_rows(
    html: &str,
    html_offset: usize,
    host: &impl PullRequestBodyHost,
) -> Option<TableRows> {
    struct OpenCell {
        tag: String,
        content_start: usize,
    }
    let mut rows: TableRows = Vec::new();
    let mut row: Option<Vec<PullRequestBodyTableCell>> = None;
    let mut cell: Option<OpenCell> = None;
    let mut opened = false;
    let mut closed = false;
    let mut cursor = 0;
    for tag in structure_tags(html) {
        if let Some(open) = cell.take() {
            if !tag.closing || tag.name != open.tag {
                return None;
            }
            let content = html.get(open.content_start..tag.start)?;
            // Indented HTML would render as a code block once the cell is markdown on its own.
            if content
                .split('\n')
                .any(|line| is_indented_code(line) && !js_trim(line).is_empty())
            {
                return None;
            }
            row.as_mut()?.push(PullRequestBodyTableCell {
                header: tag.name == "th",
                segments: split_body_at(content, html_offset + open.content_start, host),
            });
        } else {
            if !js_trim(html.get(cursor..tag.start)?).is_empty() {
                return None;
            }
            let table_open = opened && !closed;
            match tag.name.as_str() {
                "table" => {
                    let refused = if tag.closing {
                        !table_open || row.is_some()
                    } else {
                        opened
                    };
                    if refused {
                        return None;
                    }
                    opened = true;
                    closed = tag.closing;
                }
                "tr" => {
                    if !table_open || tag.closing == row.is_none() {
                        return None;
                    }
                    if tag.closing {
                        rows.push(row.take()?);
                    } else {
                        row = Some(Vec::new());
                    }
                }
                "td" | "th" => {
                    if tag.closing || row.is_none() || has_cell_span(tag.attributes) {
                        return None;
                    }
                    cell = Some(OpenCell {
                        tag: tag.name.clone(),
                        content_start: tag.end,
                    });
                }
                _ => {
                    if !table_open || row.is_some() {
                        return None;
                    }
                }
            }
        }
        cursor = tag.end;
    }
    if !closed || !js_trim(html.get(cursor..)?).is_empty() {
        return None;
    }
    rows.retain(|cells| !cells.is_empty());
    Some(rows)
}

/// The table opening at `start`, through its matching close. `end` is the last line looked at
/// even when the table is not usable, so the caller never re-reads an inner table on its own.
fn media_table_at(
    lines: &[&str],
    start: usize,
    start_offset: usize,
    host: &impl PullRequestBodyHost,
) -> (usize, Option<TableRows>) {
    let last_candidate = (start + TABLE_MAX_LINES).min(lines.len()).saturating_sub(1);
    let mut depth: i64 = 0;
    let mut end = start;
    loop {
        let line = lines.get(end).copied().unwrap_or_default();
        depth += count_table_opens(line) as i64 - count_table_closes(line) as i64;
        if depth <= 0 || end >= last_candidate {
            break;
        }
        end += 1;
    }
    let last = lines.get(end).copied().unwrap_or_default();
    if depth != 0 || !ends_with_ci(last, "</table>") {
        return (end, None);
    }
    // Lifting attachment links out of a table's cells would tear the table apart.
    let html = lines.get(start..=end).unwrap_or_default().join("\n");
    let rows = table_rows(&html, start_offset, host);
    let has_media = rows.as_ref().is_some_and(|rows| {
        rows.iter().any(|cells| {
            cells.iter().any(|cell| {
                cell.segments
                    .iter()
                    .any(|segment| matches!(segment, PullRequestBodySegment::Attachment { .. }))
            })
        })
    });
    (end, if has_media { rows } else { None })
}

/// Each markdown segment renders as its own document, so it leads with the body's definitions.
/// Leading, they win over a later redefinition in the segment, as the first one does in the body.
fn with_definitions(segment: PullRequestBodySegment, definitions: &str) -> PullRequestBodySegment {
    match segment {
        PullRequestBodySegment::Attachment { .. } => segment,
        PullRequestBodySegment::Table { id, rows } => PullRequestBodySegment::Table {
            id,
            rows: rows
                .into_iter()
                .map(|cells| {
                    cells
                        .into_iter()
                        .map(|cell| PullRequestBodyTableCell {
                            header: cell.header,
                            segments: cell
                                .segments
                                .into_iter()
                                .map(|inner| with_definitions(inner, definitions))
                                .collect(),
                        })
                        .collect()
                })
                .collect(),
        },
        PullRequestBodySegment::Markdown {
            id,
            text,
            source_offset,
        } => {
            if !text.contains('[') {
                return PullRequestBodySegment::Markdown {
                    id,
                    text,
                    source_offset,
                };
            }
            PullRequestBodySegment::Markdown {
                id,
                text: format!("{definitions}{text}"),
                source_offset: source_offset - definitions.len() as i64,
            }
        }
    }
}

fn segments_with_references(segments: &[PullRequestBodySegment]) -> usize {
    segments
        .iter()
        .map(|segment| match segment {
            PullRequestBodySegment::Markdown { text, .. } => usize::from(text.contains('[')),
            PullRequestBodySegment::Table { rows, .. } => rows
                .iter()
                .flatten()
                .map(|cell| segments_with_references(&cell.segments))
                .sum(),
            PullRequestBodySegment::Attachment { .. } => 0,
        })
        .sum()
}

/// TS `splitPullRequestBody`. `find_definitions` is TS `FindReferenceDefinitions`: the first
/// definition of each label in a body, each on one line.
pub fn split_pull_request_body(
    body: &str,
    find_definitions: impl Fn(&str) -> Vec<String>,
    host: &impl PullRequestBodyHost,
) -> Vec<PullRequestBodySegment> {
    let segments = split_body_at(body, 0, host);
    // One markdown segment is the whole body, which resolves its own references.
    let whole = segments.len() == 1
        && matches!(
            segments.first(),
            Some(PullRequestBodySegment::Markdown { .. })
        );
    if whole || !body.contains("]:") {
        return segments;
    }
    let definitions = find_definitions(body);
    if definitions.is_empty() {
        return segments;
    }
    let leading = format!("{}\n\n", definitions.join("\n"));
    // Past the budget the body renders as one document: its media stays links, its references
    // resolve.
    let added = leading
        .encode_utf16()
        .count()
        .saturating_mul(segments_with_references(&segments));
    if added > DEFINITIONS_MAX_ADDED_LENGTH {
        let text = strip_leading_newlines(body);
        return vec![PullRequestBodySegment::Markdown {
            id: "markdown:0".to_owned(),
            text: js_trim_end(text).to_owned(),
            source_offset: (body.len() - text.len()) as i64,
        }];
    }
    segments
        .into_iter()
        .map(|segment| with_definitions(segment, &leading))
        .collect()
}

/// Blank lines around a run are dropped, but never leading spaces: four of them open an
/// indented code block, so trimming a run would silently turn code into prose.
fn flush_markdown(
    segments: &mut Vec<PullRequestBodySegment>,
    markdown: &mut Vec<&str>,
    markdown_start: usize,
) {
    let joined = markdown.join("\n");
    markdown.clear();
    let text = strip_leading_newlines(&joined);
    let source_offset = (markdown_start + joined.len() - text.len()) as i64;
    if !js_trim(text).is_empty() {
        segments.push(PullRequestBodySegment::Markdown {
            id: format!("markdown:{}", segments.len()),
            text: js_trim_end(text).to_owned(),
            source_offset,
        });
    }
}

struct OpenFence<'a> {
    marker: &'a str,
    flush_left: bool,
}

/// `base_offset` is where `body` starts in the whole body, so a table cell's edits write back.
fn split_body_at(
    body: &str,
    base_offset: usize,
    host: &impl PullRequestBodyHost,
) -> Vec<PullRequestBodySegment> {
    let mut segments: Vec<PullRequestBodySegment> = Vec::new();
    let mut markdown: Vec<&str> = Vec::new();
    let mut markdown_start = 0;
    let mut open_fence: Option<OpenFence<'_>> = None;

    let lines: Vec<&str> = body.split('\n').collect();
    let mut table_scanned_through: Option<usize> = None;
    let mut line_start = base_offset;
    let mut index = 0;
    while let Some(&line) = lines.get(index) {
        'line: {
            if markdown.is_empty() {
                markdown_start = line_start;
            }
            let fence_match = fence_match(line);
            // ```` ```npm test``` ```` is a code span, not an opener that would flip every later
            // fence. A span that runs past this line is left an opener, so its lines stay out of
            // media.
            let is_inline_code = open_fence.is_none()
                && fence_match.is_some_and(|(marker, info)| {
                    marker.starts_with('`')
                        && info
                            .split(|c| c != '`')
                            .any(|run| run.len() == marker.len())
                });
            if let Some((fence, info)) = fence_match.filter(|_| !is_inline_code) {
                // A fence closes only on the same marker, at least as long as the one that opened
                // it, and with nothing after it. Under a fence opened at the margin, an
                // indented-code line is content too.
                match &open_fence {
                    None => {
                        open_fence = Some(OpenFence {
                            marker: fence,
                            flush_left: line.starts_with(fence),
                        });
                    }
                    Some(open) => {
                        let closes = fence.as_bytes().first() == open.marker.as_bytes().first()
                            && fence.len() >= open.marker.len()
                            && js_trim(info).is_empty()
                            && !(open.flush_left && is_indented_code(line));
                        if closes {
                            open_fence = None;
                        }
                    }
                }
                markdown.push(line);
                break 'line;
            }
            if open_fence.is_some() || is_indented_code(line) {
                markdown.push(line);
                break 'line;
            }

            if table_scanned_through.is_none_or(|through| index > through) && is_table_start(line) {
                let (end, rows) = media_table_at(&lines, index, line_start, host);
                table_scanned_through = Some(end);
                if let Some(rows) = rows {
                    flush_markdown(&mut segments, &mut markdown, markdown_start);
                    segments.push(PullRequestBodySegment::Table {
                        id: format!("table:{}", segments.len()),
                        rows,
                    });
                    while index < end {
                        line_start += lines.get(index).map_or(0, |line| line.len()) + 1;
                        index += 1;
                    }
                    break 'line;
                }
            }

            if let Some((url, media)) = attachment_from_line(line, host) {
                flush_markdown(&mut segments, &mut markdown, markdown_start);
                segments.push(PullRequestBodySegment::Attachment {
                    id: format!("attachment:{}", segments.len()),
                    url,
                    media,
                });
                break 'line;
            }

            if !is_standalone_video_tag(line) {
                markdown.push(line);
                break 'line;
            }
            let last_candidate = (index + VIDEO_TAG_MAX_LINES).min(lines.len()) - 1;
            let mut cursor = index;
            while cursor < last_candidate
                && !contains_ci(lines.get(cursor).copied().unwrap_or_default(), "</video>")
            {
                cursor += 1;
            }
            let source = if ends_with_ci(lines.get(cursor).copied().unwrap_or_default(), "</video>")
            {
                video_tag_src(&lines.get(index..=cursor).unwrap_or_default().join("\n"))
                    .map(str::to_owned)
            } else {
                None
            };
            match source.filter(|source| host.is_web_url(source)) {
                Some(url) => {
                    flush_markdown(&mut segments, &mut markdown, markdown_start);
                    segments.push(PullRequestBodySegment::Attachment {
                        id: format!("attachment:{}", segments.len()),
                        url,
                        media: AttachmentMedia::Video,
                    });
                    while index < cursor {
                        line_start += lines.get(index).map_or(0, |line| line.len()) + 1;
                        index += 1;
                    }
                }
                // Unclosed, or nothing linkable in it: prose. Only this line is consumed, so the
                // lines that were looked at are still parsed on their own terms.
                None => markdown.push(line),
            }
        }
        line_start += lines.get(index).map_or(0, |line| line.len()) + 1;
        index += 1;
    }

    flush_markdown(&mut segments, &mut markdown, markdown_start);
    segments
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use AttachmentMedia::{Image, Video};

    const REC: &str =
        "https://github.com/user-attachments/assets/2f8c1a90-1b2c-4d5e-8f90-abcdef123456";
    const V: &str = "https://example.com/a.mp4";

    struct TestHost;

    impl PullRequestBodyHost for TestHost {
        fn is_web_url(&self, url: &str) -> bool {
            strip_web_scheme(url).is_some_and(|rest| !rest.is_empty()) && !url.contains(is_js_space)
        }

        fn is_video_media_url(&self, url: &str) -> bool {
            url.strip_prefix("https://github.com/user-attachments/assets/")
                .is_some_and(|id| {
                    !id.is_empty()
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                })
        }
    }

    fn split(body: &str) -> Vec<PullRequestBodySegment> {
        split_pull_request_body(body, |_| vec![], &TestHost)
    }

    fn split_with(body: &str, defs: &[&str]) -> Vec<PullRequestBodySegment> {
        let defs: Vec<String> = defs.iter().map(|d| (*d).to_owned()).collect();
        split_pull_request_body(body, move |_| defs.clone(), &TestHost)
    }

    fn md(id: &str, text: &str, off: i64) -> PullRequestBodySegment {
        PullRequestBodySegment::Markdown {
            id: id.to_owned(),
            text: text.to_owned(),
            source_offset: off,
        }
    }

    fn att(id: &str, url: &str, media: AttachmentMedia) -> PullRequestBodySegment {
        PullRequestBodySegment::Attachment {
            id: id.to_owned(),
            url: url.to_owned(),
            media,
        }
    }

    fn table(id: &str, rows: Vec<Vec<PullRequestBodyTableCell>>) -> PullRequestBodySegment {
        PullRequestBodySegment::Table {
            id: id.to_owned(),
            rows,
        }
    }

    fn cell(header: bool, segments: Vec<PullRequestBodySegment>) -> PullRequestBodyTableCell {
        PullRequestBodyTableCell { header, segments }
    }

    fn prose(segments: &[PullRequestBodySegment]) -> Vec<(String, i64)> {
        segments
            .iter()
            .flat_map(|segment| match segment {
                PullRequestBodySegment::Markdown {
                    text,
                    source_offset,
                    ..
                } => vec![(text.clone(), *source_offset)],
                PullRequestBodySegment::Table { rows, .. } => rows
                    .iter()
                    .flatten()
                    .flat_map(|cell| prose(&cell.segments))
                    .collect(),
                PullRequestBodySegment::Attachment { .. } => vec![],
            })
            .collect()
    }

    // 1
    #[test]
    fn lifts_a_dropped_video_and_keeps_the_prose_around_it() {
        assert_eq!(
            split(&format!("Before\n\n{REC}\n\nAfter")),
            vec![
                md("markdown:0", "Before", 0),
                att("attachment:1", REC, Video),
                md("markdown:2", "After", 89),
            ]
        );
    }

    // 2
    #[test]
    fn places_each_prose_run_at_its_offset_including_inside_a_media_table() {
        let body = "\n\n- [ ] Before\r\n\nhttps://example.com/shot.png\n\n\n<video controls>\n  <source src=\"https://example.com/a.mp4\">\n</video>\n    - [ ] code\n- [x] After\n\r\n<table>\r\n<tr><td>\r\n\r\n- [ ] In a cell\r\n\r\n</td><td>\r\n\r\nhttps://example.com/b.mp4\r\n\r\n</td></tr>\r\n</table>\r\n- [ ] Last\n";
        let runs = prose(&split(body));
        let texts: Vec<&str> = runs.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                "- [ ] Before",
                "    - [ ] code\n- [x] After",
                "- [ ] In a cell",
                "- [ ] Last",
            ]
        );
        for (text, off) in &runs {
            let off = usize::try_from(*off).unwrap();
            assert_eq!(&body[off..off + text.len()], text);
        }
    }

    // 3
    #[test]
    fn reads_the_source_out_of_a_multi_line_video_tag() {
        assert_eq!(
            split("<video controls>\n  <source src=\"https://example.com/a.webm\">\n</video>"),
            vec![att("attachment:0", "https://example.com/a.webm", Video)]
        );
    }

    // 4
    #[test]
    fn leaves_an_img_tag_in_the_markdown() {
        let body = "<img width=\"1414\" alt=\"image\" src=\"https://github.com/user-attachments/assets/7195f963-51a9-4331-be74-3e06be760422\" />";
        assert_eq!(split(body), vec![md("markdown:0", body, 0)]);
    }

    // 5
    #[test]
    fn keeps_non_media_and_code_as_one_markdown_segment() {
        for body in [
            "https://example.com/page\n\n[the docs](https://example.com/docs)",
            "```\nhttps://example.com/demo.mp4\n```",
            "```\r\nhttps://example.com/demo.mp4\r\n```",
            "```\n~~~\nhttps://example.com/demo.mp4\n```",
            "Before <video src=\"https://example.com/a.mp4\"></video> after",
            "```\n```javascript\nhttps://example.com/demo.mp4\n```",
            "```foo`\nhttps://example.com/demo.mp4\nbar```",
            "    https://example.com/demo.mp4",
            "<video src=\"https://example.com/a.mp4\">\nstill prose\nmore prose",
            "<video src=\"javascript:alert(1)\"></video>",
            "See [recording](https://drop.example.com/a.mp4) for context.\n\n```md\nhttps://drop.example.com/a.png\n```",
            "<table>\n<tr><td>a</td><td>b</td></tr>\n</table>",
        ] {
            assert_eq!(split(body), vec![md("markdown:0", body, 0)], "{body:?}");
        }
    }

    // 6
    #[test]
    fn closes_a_crlf_fence_before_the_next_video() {
        let code = "```html\r\n<video src=\"https://example.com/example.mp4\"></video>\r\n```";
        assert_eq!(
            split(&format!("{code}\r\n\r\nhttps://example.com/demo.mp4\r\n")),
            vec![
                md("markdown:0", code, 0),
                att("attachment:1", "https://example.com/demo.mp4", Video),
            ]
        );
    }

    // 7
    #[test]
    fn keeps_a_tab_indented_fence_inside_a_margin_fence() {
        for code in [
            "```\n\t```\nhttps://example.com/sample.mp4\n```",
            "- List\n\n\t```md\n  https://example.com/sample.mp4\n\t```",
        ] {
            assert_eq!(
                split(&format!("{code}\n\nhttps://example.com/demo.mp4")),
                vec![
                    md("markdown:0", code, 0),
                    att("attachment:1", "https://example.com/demo.mp4", Video),
                ],
                "{code:?}"
            );
        }
    }

    // 8
    #[test]
    fn keeps_a_captioned_video_tag_as_prose() {
        let captioned =
            "<video src=\"https://example.com/a.mp4\"></video> Before the fix\n\nIt opens.";
        assert_eq!(
            split(&format!(
                "{captioned}\n\n<video src=\"https://example.com/b.mp4\"></video>"
            )),
            vec![
                md("markdown:0", captioned, 0),
                att("attachment:1", "https://example.com/b.mp4", Video),
            ]
        );
    }

    // 9
    #[test]
    fn treats_a_one_line_code_span_as_no_fence() {
        let code = "```\nhttps://example.com/b.png\n```";
        assert_eq!(
            split(&format!(
                "```npm test``` passes.\n\nhttps://example.com/demo.mp4\n\n{code}"
            )),
            vec![
                md("markdown:0", "```npm test``` passes.", 0),
                att("attachment:1", "https://example.com/demo.mp4", Video),
                md("markdown:2", code, 54),
            ]
        );
    }

    // 10
    #[test]
    fn stays_linear_on_hostile_input() {
        let bodies = [
            format!("a{}b", " ".repeat(1_000_000)),
            format!("{}</video>", "<video ".repeat(150_000)),
            format!("{}\u{2028}x", "`".repeat(100_000)),
        ];
        for body in &bodies {
            assert_eq!(split(body), vec![md("markdown:0", body, 0)]);
        }
    }

    // 11
    #[test]
    fn reads_media_kind_from_the_extension() {
        for (body, url, media) in [
            (
                "https://drop.example.com/capture.PNG?token=abc#preview",
                "https://drop.example.com/capture.PNG?token=abc#preview",
                Image,
            ),
            (
                "[Recording](https://drop.example.com/recording.mov)",
                "https://drop.example.com/recording.mov",
                Video,
            ),
            (
                "<https://drop.example.com/shot.webp>",
                "https://drop.example.com/shot.webp",
                Image,
            ),
        ] {
            assert_eq!(
                split(body),
                vec![att("attachment:0", url, media)],
                "{body:?}"
            );
        }
    }

    // 12
    #[test]
    fn keeps_a_before_after_table_together() {
        let before =
            "https://github.com/user-attachments/assets/c69c7c1c-ef2f-47dd-97e8-fe42e40712eb";
        let after =
            "https://github.com/user-attachments/assets/1867b6ec-4f88-4248-b2df-6b0f9808105b";
        let body = format!(
            "Intro\n\n<table>\n<tr><th>Before</th><th>After</th></tr>\n<tr>\n<td>\n\n{before}\n\n</td>\n<td>\n\n{after}\n\n</td>\n</tr>\n</table>\n\nOutro"
        );
        assert_eq!(
            split(&body),
            vec![
                md("markdown:0", "Intro", 0),
                table(
                    "table:1",
                    vec![
                        vec![
                            cell(true, vec![md("markdown:0", "Before", 23)]),
                            cell(true, vec![md("markdown:0", "After", 38)]),
                        ],
                        vec![
                            cell(false, vec![att("attachment:0", before, Video)]),
                            cell(false, vec![att("attachment:0", after, Video)]),
                        ],
                    ]
                ),
                md("markdown:2", "Outro", 261),
            ]
        );
    }

    // 13
    #[test]
    fn reads_a_quoted_gt_in_a_cell_attribute() {
        let body = format!(
            "<table>\n<tr><td title=\"Before > after\">Caption</td><td>\n\n{V}\n\n</td></tr>\n</table>"
        );
        assert_eq!(
            split(&body),
            vec![table(
                "table:0",
                vec![vec![
                    cell(false, vec![md("markdown:0", "Caption", 39)]),
                    cell(false, vec![att("attachment:0", V, Video)]),
                ]]
            )]
        );
    }

    // 14
    #[test]
    fn refuses_tables_that_are_not_only_rows_and_cells() {
        for (open, close) in [
            (
                "<table>\n<caption>Before upgrading</caption>\n<tr><td>",
                "</td></tr>\n</table>",
            ),
            (
                "<table>\nBefore upgrading\n<tr><td>",
                "</td></tr>\n</table>",
            ),
            ("<table>\n<tr>Before upgrading<td>", "</td></tr>\n</table>"),
            (
                "<table>\n<tr><td>\n<table>\n<tr><td>",
                "</td></tr>\n</table>\n</td></tr>\n</table>",
            ),
            ("<table>\n<tr><td>", ""),
            ("<table>\n<tr><td colspan=\"2\">", "</td></tr>\n</table>"),
            (
                "<table>\n  <tr>\n    <th>\n      Before\n    </th>\n  </tr>\n  <tr><td>",
                "</td></tr>\n</table>",
            ),
            (
                "<table>\n<tr><td>\n \tBefore\n</td><td>",
                "</td></tr>\n</table>",
            ),
        ] {
            let body = format!("{open}\n\n{V}\n\n{close}");
            let mut expected = vec![md("markdown:0", open, 0), att("attachment:1", V, Video)];
            if !close.is_empty() {
                expected.push(md("markdown:2", close, (body.len() - close.len()) as i64));
            }
            assert_eq!(split(&body), expected, "{open:?}");
        }
    }

    // 15
    #[test]
    fn renders_the_body_whole_past_the_definitions_budget() {
        let definitions: Vec<String> = (0..400)
            .map(|i| format!("[d{i}]: https://example.com/{}{i}", "x".repeat(60)))
            .collect();
        let uses = vec![format!("[use][d1]\n{REC}"); 1200].join("\n");
        let body = format!("\n{}\n\n{uses}\n", definitions.join("\n"));
        let segments = split_pull_request_body(&body, |_| definitions.clone(), &TestHost);
        assert_eq!(segments, vec![md("markdown:0", js_trim(&body), 1)]);
    }

    const GUIDE: &str = "[guide]: https://example.com/docs";

    // 16
    #[test]
    fn leads_each_piece_with_a_later_definition() {
        let body = format!("See [the docs][guide].\n\n{REC}\n\n{GUIDE}");
        assert_eq!(
            split_with(&body, &[GUIDE]),
            vec![
                md(
                    "markdown:0",
                    "[guide]: https://example.com/docs\n\nSee [the docs][guide].",
                    -35
                ),
                att("attachment:1", REC, Video),
                md(
                    "markdown:2",
                    "[guide]: https://example.com/docs\n\n[guide]: https://example.com/docs",
                    70
                ),
            ]
        );
    }

    // 17
    #[test]
    fn leads_each_piece_with_an_earlier_definition() {
        let body = format!("{GUIDE}\n\n{REC}\n\nSee [the docs][guide].");
        assert_eq!(
            split_with(&body, &[GUIDE]),
            vec![
                md(
                    "markdown:0",
                    "[guide]: https://example.com/docs\n\n[guide]: https://example.com/docs",
                    -35
                ),
                att("attachment:1", REC, Video),
                md(
                    "markdown:2",
                    "[guide]: https://example.com/docs\n\nSee [the docs][guide].",
                    81
                ),
            ]
        );
    }

    // 18
    #[test]
    fn leads_with_a_definition_written_across_a_quote() {
        let def = "[guide]: https://example.com/docs \"The guide\"";
        let body = format!(
            "> [guide]:\r\n> https://example.com/docs\r\n> \"The guide\"\n\n{REC}\n\nSee [the docs][guide]."
        );
        assert_eq!(
            split_with(&body, &[def]),
            vec![
                md(
                    "markdown:0",
                    "[guide]: https://example.com/docs \"The guide\"\n\n> [guide]:\r\n> https://example.com/docs\r\n> \"The guide\"",
                    -47
                ),
                att("attachment:1", REC, Video),
                md(
                    "markdown:2",
                    "[guide]: https://example.com/docs \"The guide\"\n\nSee [the docs][guide].",
                    89
                ),
            ]
        );
    }

    // 19
    #[test]
    fn leads_table_cells_with_the_definitions() {
        let body = format!(
            "<table><tr><td>\n\nSee [the docs][guide].\n\n</td><td>\n\n{REC}\n\n</td></tr></table>\n\n{GUIDE}"
        );
        assert_eq!(
            split_with(&body, &[GUIDE]),
            vec![
                table(
                    "table:0",
                    vec![vec![
                        cell(
                            false,
                            vec![md(
                                "markdown:0",
                                "[guide]: https://example.com/docs\n\nSee [the docs][guide].",
                                -18
                            )]
                        ),
                        cell(false, vec![att("attachment:0", REC, Video)]),
                    ]]
                ),
                md(
                    "markdown:1",
                    "[guide]: https://example.com/docs\n\n[guide]: https://example.com/docs",
                    118
                ),
            ]
        );
    }

    // 20
    #[test]
    fn keeps_the_first_definition_ahead_of_a_redefinition() {
        let first = "[guide]: https://example.com/first";
        let body = format!(
            "{first}\n\n{REC}\n\nSee [the docs][guide].\n\n[GUIDE]: https://example.com/second"
        );
        assert_eq!(
            split_with(&body, &[first]),
            vec![
                md(
                    "markdown:0",
                    "[guide]: https://example.com/first\n\n[guide]: https://example.com/first",
                    -36
                ),
                att("attachment:1", REC, Video),
                md(
                    "markdown:2",
                    "[guide]: https://example.com/first\n\nSee [the docs][guide].\n\n[GUIDE]: https://example.com/second",
                    81
                ),
            ]
        );
    }

    // 21
    #[test]
    fn adds_nothing_when_the_finder_finds_nothing() {
        let body = format!(
            "```md\n[guide]: https://example.com/docs\n```\n\n{REC}\n\nSee [the docs][guide]."
        );
        assert_eq!(
            split_with(&body, &[]),
            vec![
                md(
                    "markdown:0",
                    "```md\n[guide]: https://example.com/docs\n```",
                    0
                ),
                att("attachment:1", REC, Video),
                md("markdown:2", "See [the docs][guide].", 126),
            ]
        );
    }

    // 22
    #[test]
    fn keeps_offsets_pointing_into_the_body_past_the_definitions() {
        let body = format!("{GUIDE}\n\n{REC}\n\n- [ ] Read [the docs][guide]");
        let segments = split_with(&body, &[GUIDE]);
        let text = "[guide]: https://example.com/docs\n\n- [ ] Read [the docs][guide]";
        assert_eq!(segments.last(), Some(&md("markdown:2", text, 81)));
        let at = 81 + i64::try_from(text.find("[ ]").unwrap()).unwrap();
        assert_eq!(
            &body[usize::try_from(at).unwrap()..],
            "[ ] Read [the docs][guide]"
        );
    }

    // 23
    #[test]
    fn leaves_segments_alone_when_the_body_has_brackets_but_no_definitions() {
        assert_eq!(
            split(&format!("intro ]: no defs\n\n{V}\n\nSee [x][y]")),
            vec![
                md("markdown:0", "intro ]: no defs", 0),
                att("attachment:1", V, Video),
                md("markdown:2", "See [x][y]", 45),
            ]
        );
    }

    // 24
    #[test]
    fn reads_extensions_before_a_query_or_fragment_only() {
        assert_eq!(
            split(
                "https://example.com/a.mp4?x=1#t\nhttps://example.com/a.MP4\nhttps://example.com/page.png.html"
            ),
            vec![
                att("attachment:0", "https://example.com/a.mp4?x=1#t", Video),
                att("attachment:1", "https://example.com/a.MP4", Video),
                md("markdown:2", "https://example.com/page.png.html", 58),
            ]
        );
    }

    // 25
    #[test]
    fn takes_the_last_src_attribute_in_a_tag() {
        assert_eq!(
            split(
                "<video data-src=\"https://example.com/a.mp4\" src='https://example.com/b.mp4'></video>"
            ),
            vec![att("attachment:0", "https://example.com/b.mp4", Video)]
        );
    }

    // 26
    #[test]
    fn reads_video_tags_case_insensitively() {
        assert_eq!(
            split("<VIDEO SRC=\"https://example.com/c.mov\"></Video>  "),
            vec![att("attachment:0", "https://example.com/c.mov", Video)]
        );
    }

    // 27
    #[test]
    fn closes_fences_on_the_same_marker_only() {
        for (body, text) in [
            (
                "~~~\n```\nhttps://example.com/a.mp4\n~~~\nhttps://example.com/b.mp4",
                "~~~\n```\nhttps://example.com/a.mp4\n~~~",
            ),
            (
                "````\n```\nhttps://example.com/a.mp4\n````\nhttps://example.com/b.mp4",
                "````\n```\nhttps://example.com/a.mp4\n````",
            ),
            (
                "   ```\nhttps://example.com/a.mp4\n   ```  \nhttps://example.com/b.mp4",
                "   ```\nhttps://example.com/a.mp4\n   ```",
            ),
        ] {
            assert_eq!(
                split(body),
                vec![
                    md("markdown:0", text, 0),
                    att("attachment:1", "https://example.com/b.mp4", Video),
                ],
                "{body:?}"
            );
        }
    }

    // 28
    #[test]
    fn reads_bare_and_linked_urls_exactly() {
        assert_eq!(
            split(
                "<https://example.com/a.mp4\n[x](https://example.com/a b.mp4)\n[x](https://example.com/v.mp4)"
            ),
            vec![
                att("attachment:0", "https://example.com/a.mp4", Video),
                md("markdown:1", "[x](https://example.com/a b.mp4)", 27),
                att("attachment:2", "https://example.com/v.mp4", Video),
            ]
        );
    }
}
