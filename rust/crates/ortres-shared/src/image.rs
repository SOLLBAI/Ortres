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
}
