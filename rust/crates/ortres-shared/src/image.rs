use crate::js_text::js_trim;

const IMAGE_MIME_TYPE_BY_EXTENSION: [(&str, &str); 5] = [
    ("gif", "image/gif"),
    ("jpeg", "image/jpeg"),
    ("jpg", "image/jpeg"),
    ("png", "image/png"),
    ("webp", "image/webp"),
];

const SUPPORTED_IMAGE_MIME_TYPES: [&str; 4] =
    ["image/gif", "image/jpeg", "image/png", "image/webp"];

pub const GENERIC_MIME_TYPES: [&str; 5] = [
    "application/octet-stream",
    "binary/octet-stream",
    "application/unknown",
    "video/mp2t",
    "video/vnd.dlna.mpeg-tts",
];

/// `mimeType.split(";", 1)[0].trim().toLowerCase()`.
pub fn base_mime_type(mime_type: &str) -> String {
    let head = match mime_type.split(';').next() {
        Some(head) => head,
        None => mime_type,
    };
    js_trim(head).to_lowercase()
}

fn is_generic(mime_type: &str) -> bool {
    GENERIC_MIME_TYPES.contains(&mime_type)
}

pub fn is_svg_attachment(name: &str, mime_type: &str) -> bool {
    let base = base_mime_type(mime_type);
    if base == "image/svg+xml" {
        return true;
    }
    if !(base.is_empty() || is_generic(&base)) {
        return false;
    }
    name.len() >= 4 && name.as_bytes()[name.len() - 4..].eq_ignore_ascii_case(b".svg")
}

pub fn image_mime_type(name: &str, mime_type: &str) -> Option<&'static str> {
    let base = base_mime_type(mime_type);
    if let Some(supported) = SUPPORTED_IMAGE_MIME_TYPES
        .iter()
        .find(|supported| **supported == base)
    {
        return Some(supported);
    }
    if base.starts_with("image/") {
        return None;
    }
    // Infer from filenames only for missing or generic MIME types; extensions must not override a definite type.
    if !base.is_empty() && !is_generic(&base) {
        return None;
    }
    let dot_index = name.rfind('.')?;
    let extension = name.get(dot_index + 1..)?.to_lowercase();
    let extension = js_trim(&extension);
    IMAGE_MIME_TYPE_BY_EXTENSION
        .iter()
        .find(|(candidate, _)| *candidate == extension)
        .map(|(_, mime)| *mime)
}

const IMAGE_EXTENSION_BY_MIME_TYPE: [(&str, &str); 11] = [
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

const SAFE_IMAGE_FILE_EXTENSIONS: [&str; 12] = [
    ".avif", ".bmp", ".gif", ".heic", ".heif", ".ico", ".jpeg", ".jpg", ".png", ".svg", ".tiff",
    ".webp",
];

/// Effect's `Mime.getExtension`, limited to the safe image extensions.
fn standard_image_extension(mime_type: &str) -> Option<&'static str> {
    match base_mime_type(mime_type).as_str() {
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

/// `inferImageExtension` of `apps/server/src/imageMime.ts`.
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
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn detects_image_and_svg_attachments() {
        let rows: [(&str, &str, Option<&str>, bool); 18] = [
            ("a.png", "", Some("image/png"), false),
            (
                "a.PNG",
                "application/octet-stream",
                Some("image/png"),
                false,
            ),
            ("a.jpg", "image/JPEG; charset=x", Some("image/jpeg"), false),
            ("a.svg", "image/svg+xml", None, true),
            ("a.tiff", "image/tiff", None, false),
            ("a.png", "text/plain", None, false),
            ("noext", "", None, false),
            ("a. Png ", "", Some("image/png"), false),
            ("clip.MP4", "", None, false),
            ("clip.mov", "video/quicktime", None, false),
            ("clip.ts", "video/mp2t", None, false),
            ("clip.webm", "binary/octet-stream", None, false),
            ("x.SVG", "", None, true),
            ("x.svg", "video/vnd.dlna.mpeg-tts", None, true),
            ("x.svg", "text/xml", None, false),
            ("a.webp", " IMAGE/WEBP ", Some("image/webp"), false),
            ("clip.mkv", "video/x-matroska", None, false),
            ("clip.avi", "audio/x", None, false),
        ];
        for (name, mime_type, image, svg) in rows {
            assert_eq!(
                image_mime_type(name, mime_type),
                image,
                "image for ({name:?}, {mime_type:?})"
            );
            assert_eq!(
                is_svg_attachment(name, mime_type),
                svg,
                "svg for ({name:?}, {mime_type:?})"
            );
        }
    }

    #[test]
    fn normalizes_base_mime_types() {
        assert_eq!(base_mime_type(" IMAGE/WEBP ; charset=x"), "image/webp");
        assert_eq!(base_mime_type("text/plain"), "text/plain");
        assert_eq!(base_mime_type(""), "");
        assert_eq!(GENERIC_MIME_TYPES.len(), 5);
    }

    /// Recorded from Node's `inferImageExtension`.
    #[test]
    fn infers_the_extension_of_an_image() {
        for (mime_type, name, expected) in [
            ("image/heic", "a.png", ".heic"),
            ("IMAGE/HEIC", "a", ".heic"),
            ("image/heic; x=1", "a", ".heic"),
            ("image/heif", "a", ".heif"),
            ("image/tiff", "a", ".tiff"),
            ("image/tiff; x=1", "a", ".bin"),
            ("image/tiff;x=1", "a.tiff", ".tiff"),
            ("image/x-icon", "a.ico", ".ico"),
            ("image/x-icon", "a", ".bin"),
            ("image/vnd.microsoft.icon", "a.ICO", ".ico"),
            ("application/octet-stream", "a.TIFF ", ".tiff"),
            ("application/octet-stream", "a.tif", ".bin"),
            ("image/unknown", "a.xyz", ".bin"),
            ("image/jxl", "a", ".bin"),
            ("", "a", ".bin"),
            (" image/png ", "a", ".png"),
            ("image/jpg", "a", ".jpg"),
            ("image/jpeg;q=1", "a", ".jpg"),
            ("image/svg+xml;charset=utf-8", "a", ".svg"),
            ("application/pdf", "a.png", ".png"),
            ("constructor", "a", ".bin"),
        ] {
            assert_eq!(
                infer_image_extension(mime_type, Some(name)),
                expected,
                "({mime_type:?}, {name:?})"
            );
        }
        assert_eq!(infer_image_extension("constructor", None), ".bin");
    }
}
