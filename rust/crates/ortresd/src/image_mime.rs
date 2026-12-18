#![allow(dead_code)]

//! Image MIME helpers, ported from `apps/server/src/imageMime.ts`.

/// `IMAGE_EXTENSION_BY_MIME_TYPE`.
pub const IMAGE_EXTENSION_BY_MIME_TYPE: [(&str, &str); 11] = [
    ("image/avif", ".avif"),
    ("image/bmp", ".bmp"),
    ("image/gif", ".gif"),
    ("image/heic", ".heic"),
    ("image/heif", ".heif"),
    ("image/jpeg", ".jpg"),
    ("image/jpg", ".jpg"),
    ("image/png", ".png"),
    ("image/svg+xml", ".svg"),
    ("image/tiff", ".tiff"),
    ("image/webp", ".webp"),
];

/// `SAFE_IMAGE_FILE_EXTENSIONS`.
pub const SAFE_IMAGE_FILE_EXTENSIONS: [&str; 12] = [
    ".avif", ".bmp", ".gif", ".heic", ".heif", ".ico", ".jpeg", ".jpg", ".png", ".svg", ".tiff",
    ".webp",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBase64DataUrl {
    pub mime_type: String,
    pub base64: String,
}

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

/// `isBase64Char`.
pub fn is_base64_char(code: u32) -> bool {
    (0x61..=0x7a).contains(&code)
        || (0x41..=0x5a).contains(&code)
        || (0x30..=0x39).contains(&code)
        || code == 0x2b
        || code == 0x2f
        || code == 0x3d
}

/// `isBase64Whitespace`.
pub fn is_base64_whitespace(code: u32) -> bool {
    code == 0x09 || code == 0x0a || code == 0x0c || code == 0x0d || code == 0x20
}

/// `parseBase64DataUrl`.
pub fn parse_base64_data_url(data_url: &str) -> Option<ParsedBase64DataUrl> {
    let trimmed = js_trim(data_url);
    let prefix = trimmed.as_bytes().get(..5)?;
    if !prefix.eq_ignore_ascii_case(b"data:") {
        return None;
    }

    let comma_index = trimmed.find(',')?;
    let header = &trimmed[5..comma_index];
    if header.is_empty() {
        return None;
    }

    let header_parts: Vec<String> = header
        .split(';')
        .map(js_trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect();
    if header_parts.len() < 2 {
        return None;
    }
    let trailing_token = header_parts.last()?.to_lowercase();
    if trailing_token != "base64" {
        return None;
    }
    let mime_type = header_parts.first()?.to_lowercase();
    if mime_type.is_empty() {
        return None;
    }

    let payload = &trimmed[comma_index + 1..];
    let bytes = payload.as_bytes();
    let mut runs: Vec<&str> = Vec::new();
    let mut run_start: Option<usize> = None;
    for (index, byte) in bytes.iter().enumerate() {
        let code = u32::from(*byte);
        if is_base64_char(code) {
            if run_start.is_none() {
                run_start = Some(index);
            }
            continue;
        }
        if !is_base64_whitespace(code) {
            return None;
        }
        if let Some(start) = run_start.take() {
            runs.push(&payload[start..index]);
        }
    }
    if let Some(start) = run_start {
        runs.push(&payload[start..]);
    }
    let base64 = if runs.len() == 1 {
        runs[0].to_string()
    } else {
        runs.join("")
    };
    if base64.is_empty() || base64.len() % 4 != 0 {
        return None;
    }
    if let Some(first_pad) = base64.find('=') {
        if base64.len() - first_pad > 2 {
            return None;
        }
        if base64.as_bytes()[first_pad..]
            .iter()
            .any(|byte| *byte != b'=')
        {
            return None;
        }
    }

    Some(ParsedBase64DataUrl { mime_type, base64 })
}

fn media_type_normalize(content_type: &str) -> String {
    let normalized = content_type.to_lowercase();
    let normalized = js_trim(&normalized);
    match normalized.find(';') {
        Some(index) => js_trim(&normalized[..index]).to_string(),
        None => normalized.to_string(),
    }
}

/// The safe first extensions from Effect's standard MIME table, which is what
/// `Mime.getExtension(mimeType)` can return for an image extension we keep.
fn standard_mime_extension(mime_type: &str) -> Option<&'static str> {
    match media_type_normalize(mime_type).as_str() {
        "image/avif" => Some("avif"),
        "image/bmp" => Some("bmp"),
        "image/gif" => Some("gif"),
        "image/heic" => Some("heic"),
        "image/heif" => Some("heif"),
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/svg+xml" => Some("svg"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

fn is_safe_extension(extension: &str) -> bool {
    SAFE_IMAGE_FILE_EXTENSIONS.contains(&extension)
}

fn extension_from_file_name(file_name: &str) -> Option<String> {
    let file_name = js_trim(file_name);
    let dot = file_name.rfind('.')?;
    let suffix = &file_name[dot + 1..];
    if suffix.is_empty()
        || suffix.len() > 8
        || !suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(format!(".{}", suffix.to_ascii_lowercase()))
}

/// `inferImageExtension`.
pub fn infer_image_extension(mime_type: &str, file_name: Option<&str>) -> String {
    let key = mime_type.to_lowercase();
    if let Some((_, extension)) = IMAGE_EXTENSION_BY_MIME_TYPE
        .iter()
        .find(|(mime, _)| *mime == key)
    {
        return (*extension).to_string();
    }

    if let Some(extension) = standard_mime_extension(mime_type) {
        let dotted = format!(".{extension}");
        if is_safe_extension(&dotted) {
            return dotted;
        }
    }

    let file_name = file_name.map(js_trim).unwrap_or("");
    if let Some(extension) = extension_from_file_name(file_name)
        && is_safe_extension(&extension)
    {
        return extension;
    }

    ".bin".to_string()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn parsed(mime_type: &str, base64: &str) -> Option<ParsedBase64DataUrl> {
        Some(ParsedBase64DataUrl {
            mime_type: mime_type.to_string(),
            base64: base64.to_string(),
        })
    }

    #[test]
    fn parses_base64_data_url_with_mime_parameters() {
        assert_eq!(
            parse_base64_data_url("data:image/png;charset=utf-8;base64,SGVsbG8="),
            parsed("image/png", "SGVsbG8=")
        );
    }

    #[test]
    fn parses_base64_data_url_with_ascii_whitespace() {
        for space in ["\t", "\n", "\u{000c}", "\r", " "] {
            assert_eq!(
                parse_base64_data_url(&format!("data:image/png;base64,SGVs{space}bG8=\n")),
                parsed("image/png", "SGVsbG8=")
            );
        }
    }

    #[test]
    fn rejects_payload_with_characters_outside_the_base64_alphabet() {
        assert_eq!(
            parse_base64_data_url("data:image/png;base64,SGVs!bG8="),
            None
        );
        assert_eq!(
            parse_base64_data_url("data:image/png;base64,SGVs,bG8="),
            None
        );
        for space in ["\u{000b}", "\u{00a0}", "\u{2003}"] {
            assert_eq!(
                parse_base64_data_url(&format!("data:image/png;base64,SGVs{space}bG8=")),
                None
            );
        }
    }

    #[test]
    fn rejects_structurally_malformed_base64() {
        for data_url in [
            "data:image/png;base64,AB=CD===",
            "data:image/png;base64,SGV=bG8=",
            "data:image/png;base64,SGVsbG8=====AAA",
            "data:image/png;base64,SGVsbG8",
        ] {
            assert_eq!(parse_base64_data_url(data_url), None, "{data_url}");
        }
    }

    #[test]
    fn accepts_base64_with_one_or_two_trailing_padding_characters() {
        assert_eq!(
            parse_base64_data_url("data:image/png;base64,SGVsbA=="),
            parsed("image/png", "SGVsbA==")
        );
        assert_eq!(
            parse_base64_data_url("data:image/png;base64,SGVsbG8h"),
            parsed("image/png", "SGVsbG8h")
        );
    }

    #[test]
    fn rejects_empty_and_whitespace_only_payloads() {
        assert_eq!(parse_base64_data_url("data:image/png;base64,"), None);
        assert_eq!(
            parse_base64_data_url("data:image/png;base64, \t\r\n\u{000c}"),
            None
        );
    }

    #[test]
    fn parses_case_insensitive_scheme_and_mime_type() {
        assert_eq!(
            parse_base64_data_url("DATA:IMAGE/PNG;BASE64,SGVsbG8="),
            parsed("image/png", "SGVsbG8=")
        );
    }

    #[test]
    fn does_not_read_inherited_keys_from_mime_extension_map() {
        assert_eq!(infer_image_extension("constructor", None), ".bin");
    }

    #[test]
    fn infers_extensions_from_mime_parameters_and_file_names() {
        assert_eq!(infer_image_extension("image/png", None), ".png");
        assert_eq!(
            infer_image_extension("image/png; charset=utf-8", None),
            ".png"
        );
        assert_eq!(
            infer_image_extension(" IMAGE/SVG+XML ; charset=utf-8", None),
            ".svg"
        );
        assert_eq!(infer_image_extension("image/bmp; x", None), ".bmp");
        assert_eq!(infer_image_extension("image/tiff", None), ".tiff");
        assert_eq!(infer_image_extension("image/tiff; x", None), ".bin");
        assert_eq!(infer_image_extension("image/x-icon", None), ".bin");
        assert_eq!(
            infer_image_extension("application/octet-stream", Some(" photo.PNG ")),
            ".png"
        );
        assert_eq!(
            infer_image_extension("application/octet-stream", Some("pic.JPEG")),
            ".jpeg"
        );
        assert_eq!(
            infer_image_extension("application/x-custom", Some("icon.ico")),
            ".ico"
        );
        assert_eq!(
            infer_image_extension("application/x-custom", Some("notes.txt")),
            ".bin"
        );
        assert_eq!(
            infer_image_extension("application/x-custom", Some("not-an-extension.abcdefghi")),
            ".bin"
        );
    }
}
