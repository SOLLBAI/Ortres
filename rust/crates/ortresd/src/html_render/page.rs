//! The page checks of `apps/server/src/htmlRender/HtmlRender.ts`: which file may be a page, the
//! viewport height units, and the local images that are inlined. All of it blocks.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::Path;

use ortres_fs::metadata::namespaced_path;
use ortres_provider::server_adapter_prompt_resolution::base64_encode;
use ortres_shared::js_text::is_js_space;
use regex::Regex;

use super::bootstrap::js_regex;
use super::{HtmlRenderError, MAX_IMAGE_BYTES, MAX_PAGE_BYTES};
use crate::assets::media_file::realpath_walk;

/// Check only stylesheets and style attributes, even inside scripts; skip comments whole.
static CSS_SOURCE: std::sync::LazyLock<Option<Regex>> = std::sync::LazyLock::new(|| {
    js_regex(
        r#"<!--(?s:.)*?(?:-->|$)|(?i-u:<style\b)[^>]*(?:>|$)((?s:.)*?)(?:(?i-u:</style)[SPACE]*>|$)|[SPACE](?i-u:style)[SPACE]*=[SPACE]*(?:"([^"]*)(?:"|$)|'([^']*)(?:'|$)|([^SPACE>]+))"#,
    )
});

const fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The length of a number with a `vh` unit at the start of `text`.
fn viewport_height_unit_at(text: &[u8]) -> Option<usize> {
    let digits = |from: usize| {
        text[from..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    let mut at = digits(0);
    if text.get(at) == Some(&b'.') && digits(at + 1) > 0 {
        at += 1 + digits(at + 1);
    }
    if at == 0 {
        return None;
    }
    if matches!(text.get(at), Some(b's' | b'S' | b'l' | b'L' | b'd' | b'D')) {
        at += 1;
    }
    if !text
        .get(at..at + 2)
        .is_some_and(|unit| unit.eq_ignore_ascii_case(b"vh"))
    {
        return None;
    }
    at += 2;
    let goes_on = text
        .get(at)
        .is_some_and(|byte| is_word(*byte) || *byte == b'-');
    (!goes_on).then_some(at)
}

fn viewport_height_unit(css: &str) -> Option<&str> {
    let bytes = css.as_bytes();
    (0..bytes.len()).find_map(|start| {
        // It skips base64 runs, such as an inlined image that happens to contain "1vh".
        let inside = start.checked_sub(1).is_some_and(|before| {
            is_word(bytes[before]) || matches!(bytes[before], b'.' | b'+' | b'/')
        });
        if inside || !(bytes[start].is_ascii_digit() || bytes[start] == b'.') {
            return None;
        }
        let length = viewport_height_unit_at(&bytes[start..])?;
        css.get(start..start + length)
    })
}

/// `rejectViewportHeight`.
pub fn reject_viewport_height(html: &str) -> Result<(), HtmlRenderError> {
    let pattern = CSS_SOURCE.as_ref().ok_or(HtmlRenderError::Store)?;
    for captures in pattern.captures_iter(html) {
        let css = (1..=4).find_map(|group| captures.get(group));
        if let Some(found) = css.and_then(|css| viewport_height_unit(css.as_str())) {
            return Err(HtmlRenderError::ViewportHeight {
                found: found.to_owned(),
            });
        }
    }
    Ok(())
}

const IMAGE_MIME_TYPES: [(&str, &str); 9] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("svg", "image/svg+xml"),
    ("bmp", "image/bmp"),
    ("ico", "image/x-icon"),
];
const MAX_REFERENCE_UNITS: usize = 2048;

struct ImageReference {
    start: usize,
    end: usize,
}

/// The length of `/`, not `//`, or of a drive such as `c:\`.
fn absolute_path_at(text: &[u8]) -> Option<usize> {
    match text {
        [b'/', rest @ ..] => (rest.first() != Some(&b'/')).then_some(1),
        [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic() => Some(3),
        _ => None,
    }
}

/// The end of the shortest path from `from` that ends in an image extension and that `closes`
/// accepts. `allowed` says which characters it may hold.
fn image_path_end(
    html: &str,
    from: usize,
    allowed: impl Fn(char) -> bool,
    closes: impl Fn(usize) -> bool,
) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut at = from + absolute_path_at(&bytes[from..])?;
    let mut units = 0;
    loop {
        if bytes.get(at) == Some(&b'.') {
            let end = IMAGE_MIME_TYPES.iter().find_map(|(extension, _)| {
                let end = at + 1 + extension.len();
                let matches = bytes
                    .get(at + 1..end)
                    .is_some_and(|found| found.eq_ignore_ascii_case(extension.as_bytes()));
                (matches && closes(end)).then_some(end)
            });
            if end.is_some() {
                return end;
            }
        }
        let next = html[at..].chars().next().filter(|next| allowed(*next))?;
        units += next.len_utf16();
        if units > MAX_REFERENCE_UNITS {
            return None;
        }
        at += next.len_utf8();
    }
}

fn skip_js_space(html: &str, from: usize) -> usize {
    html.len() - html[from..].trim_start_matches(is_js_space).len()
}

/// The reference that starts at `at`, and where the next one may start.
fn image_reference_at(html: &str, at: usize) -> Option<(ImageReference, usize)> {
    let bytes = html.as_bytes();
    let first = *bytes.get(at)?;
    if matches!(first, b'"' | b'\'' | b'`') {
        let quote = char::from(first);
        let end = image_path_end(
            html,
            at + 1,
            |next| next != quote && next != '\r' && next != '\n',
            |end| bytes.get(end) == Some(&first),
        )?;
        return Some((ImageReference { start: at + 1, end }, end + 1));
    }
    if !bytes
        .get(at..at + 4)
        .is_some_and(|found| found.eq_ignore_ascii_case(b"url("))
    {
        return None;
    }
    let start = skip_js_space(html, at + 4);
    let closing = |end: usize| skip_js_space(html, end);
    let end = image_path_end(
        html,
        start,
        |next| !is_js_space(next) && !matches!(next, '"' | '\'' | '`' | '(' | ')'),
        |end| bytes.get(closing(end)) == Some(&b')'),
    )?;
    Some((ImageReference { start, end }, closing(end) + 1))
}

fn find_local_images(html: &str) -> Vec<ImageReference> {
    let bytes = html.as_bytes();
    let mut references = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let candidate = matches!(bytes[at], b'"' | b'\'' | b'`' | b'u' | b'U');
        match candidate.then(|| image_reference_at(html, at)).flatten() {
            Some((reference, next)) => {
                references.push(reference);
                at = next;
            }
            None => at += 1,
        }
    }
    references
}

/// Inside a JS string literal a Windows path's backslashes are escaped.
fn file_path_for(reference: &str) -> String {
    let bytes = reference.as_bytes();
    if bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':') {
        reference.replace("\\\\", "\\")
    } else {
        reference.to_owned()
    }
}

fn data_uri_prefix(path: &str) -> String {
    let extension = path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mime = IMAGE_MIME_TYPES
        .iter()
        .find(|(known, _)| *known == extension)
        .map_or("application/octet-stream", |(_, mime)| mime);
    format!("data:{mime};base64,")
}

fn base64_length(size: u64) -> u64 {
    size.div_ceil(3).saturating_mul(4)
}

/// Validate bytes, not filenames, so renamed files or symlinks cannot inline secrets.
fn is_image_bytes(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(12)];
    let part = |from: usize, to: usize| head.get(from..to.min(head.len())).unwrap_or_default();
    if head.starts_with(b"\x89PNG")
        || head.starts_with(b"\xff\xd8\xff")
        || head.starts_with(b"GIF8")
        || head.starts_with(b"\0\0\x01\0")
        || (head.starts_with(b"BM") && part(6, 10) == b"\0\0\0\0")
        || (head.starts_with(b"RIFF") && part(8, 12) == b"WEBP")
        || matches!(part(4, 12), b"ftypavif" | b"ftypavis" | b"ftypmif1")
    {
        return true;
    }
    let start = &bytes[..bytes.len().min(4096)];
    // `TextDecoder` drops a byte order mark.
    let start = start.strip_prefix(b"\xef\xbb\xbf").unwrap_or(start);
    has_svg_root(&String::from_utf8_lossy(start))
}

fn after(text: &str, token: &str, from: usize) -> Option<usize> {
    let found = text.get(from..)?.find(token)?;
    Some(from + found + token.len())
}

fn has_svg_root(text: &str) -> bool {
    let mut at = Some(0);
    while let Some(here) = at {
        let here = skip_js_space(text, here);
        let rest = &text[here..];
        if rest.starts_with("<?") {
            at = after(text, "?>", here + 2);
        } else if rest.starts_with("<!--") {
            at = after(text, "-->", here + 4);
        } else if rest
            .as_bytes()
            .get(..9)
            .is_some_and(|start| start.eq_ignore_ascii_case(b"<!doctype"))
        {
            at = after_doctype(text, here + 9);
        } else {
            // XML names are case-sensitive, and only these characters can end one here.
            return rest.starts_with("<svg")
                && matches!(
                    rest.as_bytes().get(4),
                    Some(b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>')
                );
        }
    }
    false
}

fn after_doctype(text: &str, from: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut in_subset = false;
    let mut at = from;
    while at < bytes.len() {
        let rest = &bytes[at..];
        match bytes[at] {
            b'"' => at = after(text, "\"", at + 1)?,
            b'\'' => at = after(text, "'", at + 1)?,
            _ if in_subset && rest.starts_with(b"<!--") => at = after(text, "-->", at + 4)?,
            _ if in_subset && rest.starts_with(b"<?") => at = after(text, "?>", at + 2)?,
            b'>' if !in_subset => return Some(at + 1),
            byte => {
                if byte == b'[' {
                    in_subset = true;
                } else if byte == b']' {
                    in_subset = false;
                }
                at += 1;
            }
        }
    }
    None
}

/// `None` for a file that cannot be read, which includes one that stopped being a regular file.
fn read_image(path: &str) -> Option<Vec<u8>> {
    let file = crate::assets::media_file::open_regular_file(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

pub struct Inlined {
    pub html: String,
    pub missing: Vec<String>,
}

/// `inlineLocalImages`.
pub fn inline_local_images(html: &str) -> Result<Inlined, HtmlRenderError> {
    let references = find_local_images(html);
    let path_of = |reference: &ImageReference| &html[reference.start..reference.end];

    let mut sizes: HashMap<&str, Option<u64>> = HashMap::new();
    let mut paths = Vec::new();
    for reference in &references {
        let path = path_of(reference);
        sizes.entry(path).or_insert_with(|| {
            paths.push(path);
            let file = file_path_for(path);
            is_on_a_drive(&file)
                .then(|| std::fs::metadata(namespaced_path(&file)).ok())
                .flatten()
                .filter(std::fs::Metadata::is_file)
                .map(|info| info.len())
        });
    }
    for path in &paths {
        if let Some(Some(size)) = sizes.get(path)
            && *size > MAX_IMAGE_BYTES
        {
            return Err(HtmlRenderError::ImageTooLarge {
                path: (*path).to_owned(),
                size_bytes: *size,
            });
        }
    }
    let page_bytes = references
        .iter()
        .fold(html.len() as u64, |total, reference| {
            let path = path_of(reference);
            match sizes.get(path) {
                Some(Some(size)) => {
                    (total + data_uri_prefix(path).len() as u64 + base64_length(*size))
                        .saturating_sub(path.len() as u64)
                }
                _ => total,
            }
        });
    if page_bytes > MAX_PAGE_BYTES {
        return Err(HtmlRenderError::PageTooLarge {
            size_bytes: page_bytes,
        });
    }

    // Files can grow after stat; bound each read and stop when accumulated images cannot fit.
    let mut read_bytes = 0;
    let mut data_uris: HashMap<&str, String> = HashMap::new();
    for path in &paths {
        if !matches!(sizes.get(path), Some(Some(_))) {
            continue;
        }
        let Some(bytes) = read_image(&file_path_for(path)).filter(|bytes| is_image_bytes(bytes))
        else {
            continue;
        };
        if bytes.len() as u64 > MAX_IMAGE_BYTES {
            return Err(HtmlRenderError::ImageTooLarge {
                path: (*path).to_owned(),
                size_bytes: bytes.len() as u64,
            });
        }
        read_bytes += base64_length(bytes.len() as u64);
        if read_bytes > MAX_PAGE_BYTES {
            return Err(HtmlRenderError::PageTooLarge {
                size_bytes: read_bytes,
            });
        }
        let mut uri = data_uri_prefix(path);
        uri.push_str(&base64_encode(&bytes));
        data_uris.insert(path, uri);
    }

    // A small page can name one image many times, so the size is checked before it is built.
    let inlined_bytes = references
        .iter()
        .fold(html.len() as u64, |total, reference| {
            let path = path_of(reference);
            match data_uris.get(path) {
                Some(uri) => (total + uri.len() as u64).saturating_sub(path.len() as u64),
                None => total,
            }
        });
    if inlined_bytes > MAX_PAGE_BYTES {
        return Err(HtmlRenderError::PageTooLarge {
            size_bytes: inlined_bytes,
        });
    }
    let mut inlined = String::with_capacity(inlined_bytes as usize);
    let mut cursor = 0;
    for reference in &references {
        let Some(uri) = data_uris.get(path_of(reference)) else {
            continue;
        };
        inlined.push_str(&html[cursor..reference.start]);
        inlined.push_str(uri);
        cursor = reference.end;
    }
    inlined.push_str(&html[cursor..]);
    Ok(Inlined {
        html: inlined,
        missing: paths
            .into_iter()
            .filter(|path| !data_uris.contains_key(path))
            .map(str::to_owned)
            .collect(),
    })
}

/// `HTML_DOCUMENT_START`: like the image check, judge the bytes.
fn starts_like_a_document(html: &str) -> bool {
    let Some(rest) = html.trim_start_matches(is_js_space).strip_prefix('<') else {
        return false;
    };
    let named = |rest: &str, name: &str| {
        rest.as_bytes()
            .get(..name.len())
            .is_some_and(|found| found.eq_ignore_ascii_case(name.as_bytes()))
    };
    let after = if named(rest, "!doctype") {
        let rest = &rest[8..];
        let spaced = rest.trim_start_matches(is_js_space);
        if spaced.len() == rest.len() || !named(spaced, "html") {
            return false;
        }
        &spaced[4..]
    } else if named(rest, "html") {
        &rest[4..]
    } else {
        return false;
    };
    after.starts_with(|next: char| is_js_space(next) || next == '>')
}

#[cfg(unix)]
fn links(file: &std::fs::File) -> std::io::Result<u64> {
    use std::os::unix::fs::MetadataExt as _;
    Ok(file.metadata()?.nlink())
}

#[cfg(windows)]
fn links(file: &std::fs::File) -> std::io::Result<u64> {
    Ok(winapi_util::file::information(file)?.number_of_links())
}

/// Whether Windows takes `path` for a file of its own drives. Asking a share signs in to its host
/// as the user, and a colon after the drive names another stream of a file than its content.
fn is_on_a_drive(path: &str) -> bool {
    !cfg!(windows)
        || !(ortres_paths::is_network_path(path)
            || path.chars().skip(2).any(|letter| letter == ':'))
}

fn is_page_name(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
    })
}

/// The file that `path` leads to, if its name and place allow a page.
fn resolve_page(path: &str, is_server_internal_path: impl Fn(&Path) -> bool) -> Option<String> {
    let full = std::fs::canonicalize(namespaced_path(path)).ok()?;
    // `open_media_file` wants the path as Node resolves it, which on Windows keeps 8.3 names. Such
    // a name ends in .HTM for a file.html5 too, so the full name counts as well.
    let real = if cfg!(windows) {
        realpath_walk(path).ok()?
    } else {
        full.to_str()?.to_owned()
    };
    let allowed = is_on_a_drive(&real)
        && is_page_name(Path::new(&real))
        && is_page_name(&full)
        && !is_server_internal_path(&full);
    allowed.then_some(real)
}

/// `readPageFile`.
pub async fn read_page_file(
    file_path: &str,
    is_server_internal_path: impl Fn(&Path) -> bool + Send + 'static,
) -> Result<String, HtmlRenderError> {
    let unreadable = || HtmlRenderError::File {
        path: file_path.to_owned(),
    };
    if !Path::new(file_path).is_absolute()
        || ortres_paths::is_network_path(file_path)
        || !is_on_a_drive(file_path)
    {
        return Err(unreadable());
    }
    let path = file_path.to_owned();
    // Check the resolved file, so a symlink named .html cannot reach another file.
    let resolved =
        tokio::task::spawn_blocking(move || resolve_page(&path, is_server_internal_path));
    let real_path = resolved.await.ok().flatten().ok_or_else(unreadable)?;
    // Open without following links and recheck the path, so a link or FIFO swapped in is refused.
    let opened = crate::assets::media_file::open_media_file(&real_path, None)
        .await
        .ok()
        .flatten()
        .ok_or_else(unreadable)?;
    let size = opened.info.size;
    let file = opened.file.into_std().await;
    let path = file_path.to_owned();
    let html = tokio::task::spawn_blocking(move || {
        let unreadable = || HtmlRenderError::File { path: path.clone() };
        // Unlike client reads, the caller may be sandboxed: a second hard link could give any
        // file an .html name.
        if links(&file).ok() != Some(1) {
            return Err(unreadable());
        }
        if size > MAX_PAGE_BYTES {
            return Err(HtmlRenderError::FileTooLarge {
                path: path.clone(),
                size_bytes: size,
            });
        }
        // Growth past the checked size is ignored.
        let mut bytes = Vec::new();
        file.take(size)
            .read_to_end(&mut bytes)
            .map_err(|_| unreadable())?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    })
    .await
    .map_err(|_| unreadable())??;
    if starts_like_a_document(&html) {
        Ok(html)
    } else {
        Err(unreadable())
    }
}
