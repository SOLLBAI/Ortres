#![allow(dead_code)]

//! Image MIME helpers ported from `apps/server/src/imageMime.ts`.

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

pub const SAFE_IMAGE_FILE_EXTENSIONS: [&str; 12] = [
    ".avif", ".bmp", ".gif", ".heic", ".heif", ".ico", ".jpeg", ".jpg", ".png", ".svg", ".tiff",
    ".webp",
];

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

pub fn is_base64_char(code: u32) -> bool {
    (0x61..=0x7A).contains(&code)
        || (0x41..=0x5A).contains(&code)
        || (0x30..=0x39).contains(&code)
        || code == 0x2B
        || code == 0x2F
        || code == 0x3D
}

pub fn is_base64_whitespace(code: u32) -> bool {
    code == 0x09 || code == 0x0A || code == 0x0C || code == 0x0D || code == 0x20
}

pub fn parse_base64_data_url(data_url: &str) -> Option<(String, String)> {
    let trimmed = js_trim(data_url);
    if !trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        return None;
    }
    let comma_index = trimmed.find(',')?;
    let header = trimmed.get(5..comma_index)?;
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

    let payload = trimmed.get(comma_index + 1..)?;
    let mut runs: Vec<&str> = Vec::new();
    let mut run_start: Option<usize> = None;
    for (index, byte) in payload.bytes().enumerate() {
        let code = u32::from(byte);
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
            runs.push(payload.get(start..index)?);
        }
    }
    if let Some(start) = run_start {
        runs.push(payload.get(start..)?);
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
        if base64.get(first_pad..)?.bytes().any(|byte| byte != b'=') {
            return None;
        }
    }
    Some((mime_type, base64))
}

fn normalize_media_type(content_type: &str) -> String {
    let normalized = content_type.to_lowercase();
    let normalized = js_trim(&normalized);
    match normalized.find(';') {
        Some(index) => js_trim(&normalized[..index]).to_string(),
        None => normalized.to_string(),
    }
}

fn standard_image_extension(mime_type: &str) -> Option<&'static str> {
    match normalize_media_type(mime_type).as_str() {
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

fn is_safe_image_extension(extension: &str) -> bool {
    SAFE_IMAGE_FILE_EXTENSIONS.contains(&extension)
}

fn file_name_extension(file_name: &str) -> Option<String> {
    let file_name = js_trim(file_name);
    let dot = file_name.rfind('.')?;
    let suffix = file_name.get(dot + 1..)?;
    if suffix.is_empty()
        || suffix.len() > 8
        || !suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(format!(".{}", suffix.to_ascii_lowercase()))
}

pub fn infer_image_extension(mime_type: &str, file_name: Option<&str>) -> String {
    let key = mime_type.to_lowercase();
    if let Some((_, extension)) = IMAGE_EXTENSION_BY_MIME_TYPE
        .iter()
        .find(|(mime, _)| *mime == key)
    {
        return (*extension).to_string();
    }

    if let Some(extension) = standard_image_extension(mime_type) {
        let dotted = format!(".{extension}");
        if is_safe_image_extension(&dotted) {
            return dotted;
        }
    }

    let file_name = file_name.map(js_trim).unwrap_or("");
    if let Some(extension) = file_name_extension(file_name)
        && is_safe_image_extension(&extension)
    {
        return extension;
    }
    ".bin".to_string()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn parsed(mime_type: &str, base64: &str) -> Option<(String, String)> {
        Some((mime_type.to_string(), base64.to_string()))
    }

    #[test]
    fn parses_base64_data_url_with_mime_parameters() {
        assert_eq!(
            parse_base64_data_url("data:image/png;charset=utf-8;base64,SGVsbG8="),
            parsed("image/png", "SGVsbG8=")
        );
    }

    #[test]
    fn parses_base64_data_url_with_ascii_whitespace_tab() {
        assert_eq!(
            parse_base64_data_url("data:image/png;base64,SGVs\tbG8=\n"),
            parsed("image/png", "SGVsbG8=")
        );
    }

    #[test]
    fn parses_base64_data_url_with_ascii_whitespace_newline() {
        assert_eq!(
            parse_base64_data_url("data:image/png;base64,SGVs\nbG8=\n"),
            parsed("image/png", "SGVsbG8=")
        );
    }

    #[test]
    fn parses_base64_data_url_with_ascii_whitespace_form_feed() {
        assert_eq!(
            parse_base64_data_url("data:image/png;base64,SGVs\u{000C}bG8=\n"),
            parsed("image/png", "SGVsbG8=")
        );
    }

    #[test]
    fn parses_base64_data_url_with_ascii_whitespace_carriage_return() {
        assert_eq!(
            parse_base64_data_url("data:image/png;base64,SGVs\rbG8=\n"),
            parsed("image/png", "SGVsbG8=")
        );
    }

    #[test]
    fn parses_base64_data_url_with_ascii_whitespace_space() {
        assert_eq!(
            parse_base64_data_url("data:image/png;base64,SGVs bG8=\n"),
            parsed("image/png", "SGVsbG8=")
        );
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
        for space in ["\u{000B}", "\u{00A0}", "\u{2003}"] {
            assert_eq!(
                parse_base64_data_url(&format!("data:image/png;base64,SGVs{space}bG8=")),
                None
            );
        }
    }

    #[test]
    fn rejects_structurally_malformed_base64() {
        assert_eq!(
            parse_base64_data_url("data:image/png;base64,AB=CD==="),
            None
        );
        assert_eq!(
            parse_base64_data_url("data:image/png;base64,SGV=bG8="),
            None
        );
        assert_eq!(
            parse_base64_data_url("data:image/png;base64,SGVsbG8=====AAA"),
            None
        );
        assert_eq!(parse_base64_data_url("data:image/png;base64,SGVsbG8"), None);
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
            parse_base64_data_url("data:image/png;base64, \t\r\n\u{000C}"),
            None
        );
    }

    #[test]
    fn parses_a_case_insensitive_scheme_and_mime_type() {
        assert_eq!(
            parse_base64_data_url("DATA:IMAGE/PNG;BASE64,SGVsbG8="),
            parsed("image/png", "SGVsbG8=")
        );
    }

    #[test]
    fn does_not_read_inherited_keys_from_mime_extension_map() {
        assert_eq!(infer_image_extension("constructor", None), ".bin");
    }
}
