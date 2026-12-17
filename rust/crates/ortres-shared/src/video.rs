use crate::image::{GENERIC_MIME_TYPES, base_mime_type};

const VIDEO_MIME_TYPE_BY_EXTENSION: [(&str, &str); 7] = [
    ("avi", "video/x-msvideo"),
    ("m4v", "video/mp4"),
    ("mkv", "video/x-matroska"),
    ("mov", "video/quicktime"),
    ("mp4", "video/mp4"),
    ("ogv", "video/ogg"),
    ("webm", "video/webm"),
];

pub const VIDEO_FILE_EXTENSIONS: [&str; 7] = ["avi", "m4v", "mkv", "mov", "mp4", "ogv", "webm"];

fn is_generic(mime_type: &str) -> bool {
    GENERIC_MIME_TYPES.contains(&mime_type)
}

pub fn video_mime_type(name: &str, mime_type: &str) -> Option<String> {
    let base = base_mime_type(mime_type);
    if base.starts_with("video/") && !is_generic(&base) {
        return Some(base);
    }
    if !base.is_empty() && !is_generic(&base) {
        return None;
    }
    let dot_index = name.rfind('.')?;
    let extension = name.get(dot_index + 1..)?.to_lowercase();
    VIDEO_MIME_TYPE_BY_EXTENSION
        .iter()
        .find(|(candidate, _)| *candidate == extension)
        .map(|(_, mime)| (*mime).to_owned())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn detects_video_attachments() {
        let rows: [(&str, &str, Option<&str>); 18] = [
            ("a.png", "", None),
            ("a.PNG", "application/octet-stream", None),
            ("a.jpg", "image/JPEG; charset=x", None),
            ("a.svg", "image/svg+xml", None),
            ("a.tiff", "image/tiff", None),
            ("a.png", "text/plain", None),
            ("noext", "", None),
            ("a. Png ", "", None),
            ("clip.MP4", "", Some("video/mp4")),
            ("clip.mov", "video/quicktime", Some("video/quicktime")),
            ("clip.ts", "video/mp2t", None),
            ("clip.webm", "binary/octet-stream", Some("video/webm")),
            ("x.SVG", "", None),
            ("x.svg", "video/vnd.dlna.mpeg-tts", None),
            ("x.svg", "text/xml", None),
            ("a.webp", " IMAGE/WEBP ", None),
            ("clip.mkv", "video/x-matroska", Some("video/x-matroska")),
            ("clip.avi", "audio/x", None),
        ];
        for (name, mime_type, video) in rows {
            assert_eq!(
                video_mime_type(name, mime_type),
                video.map(str::to_owned),
                "video for ({name:?}, {mime_type:?})"
            );
        }
        assert_eq!(
            VIDEO_FILE_EXTENSIONS,
            ["avi", "m4v", "mkv", "mov", "mp4", "ogv", "webm"]
        );
    }
}
