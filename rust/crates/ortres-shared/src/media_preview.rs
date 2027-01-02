//! Media MIME and preview classification, ported from `packages/shared/src/mediaPreview.ts`.

use crate::js_text::js_trim;
use crate::video::video_mime_type;
use url::Url;

pub const ICON_EXTENSION_BY_MIME_TYPE: [(&str, &str); 11] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
    ("application/pdf", "pdf"),
    ("application/zip", "zip"),
    ("application/vnd.sqlite3", "sqlite"),
    ("text/x-python", "py"),
    ("text/javascript", "js"),
    ("text/x-ruby", "rb"),
    ("text/x-shellscript", "sh"),
];

pub fn file_icon_path_for_mime_type(path: &str, mime_type: Option<&str>) -> String {
    let extension = ICON_EXTENSION_BY_MIME_TYPE
        .iter()
        .find(|(candidate, _)| *candidate == mime_type.unwrap_or(""))
        .map(|(_, extension)| *extension);
    match extension {
        Some(extension) => format!("file.{extension}"),
        None => path.to_owned(),
    }
}

pub const WORKSPACE_IMAGE_PREVIEW_EXTENSIONS: [&str; 15] = [
    ".apng", ".avif", ".bmp", ".gif", ".ico", ".heic", ".heif", ".jfif", ".jpeg", ".jpg", ".png",
    ".svg", ".tif", ".tiff", ".webp",
];

pub const IMAGE_MIME_TYPE_BY_EXTENSION: [(&str, &str); 15] = [
    (".apng", "image/apng"),
    (".avif", "image/avif"),
    (".bmp", "image/bmp"),
    (".heic", "image/heic"),
    (".heif", "image/heif"),
    (".gif", "image/gif"),
    (".ico", "image/x-icon"),
    (".jfif", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".jpg", "image/jpeg"),
    (".png", "image/png"),
    (".svg", "image/svg+xml"),
    (".tif", "image/tiff"),
    (".tiff", "image/tiff"),
    (".webp", "image/webp"),
];

pub const AUDIO_MIME_TYPE_BY_EXTENSION: [(&str, &str); 13] = [
    (".mp3", "audio/mpeg"),
    (".wav", "audio/wav"),
    (".ogg", "audio/ogg"),
    (".oga", "audio/ogg"),
    (".flac", "audio/flac"),
    (".aac", "audio/aac"),
    (".m4a", "audio/mp4"),
    (".m4b", "audio/mp4"),
    (".m4r", "audio/mp4"),
    (".opus", "audio/ogg"),
    (".aiff", "audio/aiff"),
    (".webm-audio", "audio/webm"),
    (".weba", "audio/webm"),
];

fn is_audio_extension_shape(extension: &str) -> bool {
    let mut chars = extension.chars();
    chars.next() == Some('.')
        && extension.len() >= 2
        && chars.all(|character| character.is_ascii_alphanumeric() || character == '-')
}

pub fn audio_mime_type_from_extension(extension: &str) -> Option<&'static str> {
    if !is_audio_extension_shape(extension) {
        return None;
    }
    let extension = extension.to_ascii_lowercase();
    AUDIO_MIME_TYPE_BY_EXTENSION
        .iter()
        .find(|(candidate, _)| *candidate == extension)
        .map(|(_, mime_type)| *mime_type)
}

fn is_media_extension_shape(extension: &str) -> bool {
    let mut chars = extension.chars();
    chars.next() == Some('.')
        && extension.len() >= 2
        && chars.all(|character| character.is_ascii_alphanumeric())
}

pub fn media_mime_type_from_extension(extension: &str) -> Option<String> {
    if !is_media_extension_shape(extension) {
        return None;
    }
    let extension = extension.to_ascii_lowercase();
    IMAGE_MIME_TYPE_BY_EXTENSION
        .iter()
        .find(|(candidate, _)| *candidate == extension)
        .map(|(_, mime_type)| (*mime_type).to_owned())
        .or_else(|| video_mime_type(&format!("media{extension}"), ""))
}

/// `decodeURIComponent`; `None` where it throws.
pub fn decode_uri_component(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = *bytes.get(index + 1)?;
            let low = *bytes.get(index + 2)?;
            output.push(hex_value(high)?.checked_mul(16)? + hex_value(low)?);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn data_mime_type(source: &str) -> Option<String> {
    if !source
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        return None;
    }
    let rest = &source[5..];
    let end = rest.find([',', ';'])?;
    let mime_type = &rest[..end];
    let (kind, subtype) = mime_type.split_once('/')?;
    if !kind.eq_ignore_ascii_case("image")
        && !kind.eq_ignore_ascii_case("video")
        && !kind.eq_ignore_ascii_case("audio")
    {
        return None;
    }
    if subtype.is_empty()
        || !subtype.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '+' | '-')
        })
    {
        return None;
    }
    Some(mime_type.to_ascii_lowercase())
}

fn source_path_without_query(source: &str) -> &str {
    let end = source.find(['?', '#']).unwrap_or(source.len());
    &source[..end]
}

pub fn media_mime_type(path: &str) -> Option<String> {
    let trimmed = js_trim(path);
    let source = trimmed
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .unwrap_or(trimmed);
    if let Some(mime_type) = data_mime_type(source) {
        return Some(mime_type);
    }

    let mut source_path = source_path_without_query(source).to_owned();
    let lower_prefix = source_path.to_ascii_lowercase();
    if lower_prefix.starts_with("http:")
        || lower_prefix.starts_with("https:")
        || lower_prefix.starts_with("file:")
        || lower_prefix.starts_with("//")
    {
        let base = Url::parse("https://media.invalid").ok()?;
        let parsed = base.join(source).ok()?;
        source_path = parsed.path().to_owned();
    }
    let decoded = decode_uri_component(&source_path);
    let decoded_path = decoded.as_deref().unwrap_or(&source_path);
    let basename = decoded_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(decoded_path);
    let extension_index = basename.rfind('.')?;
    let extension = &basename[extension_index..];
    media_mime_type_from_extension(extension)
        .or_else(|| audio_mime_type_from_extension(extension).map(str::to_owned))
}

pub fn media_kind_from_path(path: &str) -> Option<&'static str> {
    let mime_type = media_mime_type(path)?;
    if mime_type.starts_with("audio/") {
        Some("audio")
    } else if mime_type.starts_with("video/") {
        Some("video")
    } else {
        Some("image")
    }
}

pub fn is_workspace_image_preview_path(path: &str) -> bool {
    let literal_path = path.to_lowercase();
    WORKSPACE_IMAGE_PREVIEW_EXTENSIONS
        .iter()
        .any(|extension| literal_path.ends_with(extension))
}

pub fn is_workspace_audio_preview_path(path: &str) -> bool {
    let Some(extension_index) = path.rfind('.') else {
        return false;
    };
    audio_mime_type_from_extension(&path[extension_index..]).is_some()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn maps_icon_paths_by_mime_type() {
        assert_eq!(
            file_icon_path_for_mime_type("original/path.txt", Some("image/png")),
            "file.png"
        );
        assert_eq!(
            file_icon_path_for_mime_type("original/path.txt", Some("text/x-shellscript")),
            "file.sh"
        );
        assert_eq!(
            file_icon_path_for_mime_type("original/path.txt", Some("application/pdf")),
            "file.pdf"
        );
        assert_eq!(
            file_icon_path_for_mime_type("original/path.txt", Some("unknown/type")),
            "original/path.txt"
        );
        assert_eq!(
            file_icon_path_for_mime_type("original/path.txt", None),
            "original/path.txt"
        );
        assert_eq!(
            ICON_EXTENSION_BY_MIME_TYPE,
            [
                ("image/png", "png"),
                ("image/jpeg", "jpg"),
                ("image/gif", "gif"),
                ("image/webp", "webp"),
                ("application/pdf", "pdf"),
                ("application/zip", "zip"),
                ("application/vnd.sqlite3", "sqlite"),
                ("text/x-python", "py"),
                ("text/javascript", "js"),
                ("text/x-ruby", "rb"),
                ("text/x-shellscript", "sh"),
            ]
        );
    }

    #[test]
    fn classifies_audio_extensions_strictly() {
        assert_eq!(audio_mime_type_from_extension(".MP3"), Some("audio/mpeg"));
        assert_eq!(
            audio_mime_type_from_extension(".webm-audio"),
            Some("audio/webm")
        );
        assert_eq!(audio_mime_type_from_extension(".opus"), Some("audio/ogg"));
        assert_eq!(audio_mime_type_from_extension("mp3"), None);
        assert_eq!(audio_mime_type_from_extension(".mp 3"), None);
        assert_eq!(audio_mime_type_from_extension(".unknown"), None);
    }

    #[test]
    fn classifies_media_extensions_and_video_fallback() {
        assert_eq!(
            media_mime_type_from_extension(".PNG"),
            Some("image/png".to_owned())
        );
        assert_eq!(
            media_mime_type_from_extension(".mkv"),
            Some("video/x-matroska".to_owned())
        );
        assert_eq!(
            media_mime_type_from_extension(".webm"),
            Some("video/webm".to_owned())
        );
        assert_eq!(media_mime_type_from_extension(".webm-audio"), None);
        assert_eq!(media_mime_type_from_extension("png"), None);
        assert_eq!(media_mime_type_from_extension(".unknown"), None);
    }

    #[test]
    fn classifies_data_urls_and_authored_media_paths() {
        assert_eq!(
            media_mime_type("data:image/PNG;base64,AAAA"),
            Some("image/png".to_owned())
        );
        assert_eq!(
            media_mime_type("  <data:audio/mpeg;base64,AAAA>  "),
            Some("audio/mpeg".to_owned())
        );
        assert_eq!(
            media_mime_type("https://example.com/a/photo.jpg?size=large#view"),
            Some("image/jpeg".to_owned())
        );
        assert_eq!(
            media_mime_type("file:///tmp/my%20clip.MP4"),
            Some("video/mp4".to_owned())
        );
        assert_eq!(
            media_mime_type("C:\\Users\\a\\sound.WAV"),
            Some("audio/wav".to_owned())
        );
        assert_eq!(
            media_mime_type("assets/voice%2Eogg"),
            Some("audio/ogg".to_owned())
        );
        assert_eq!(
            media_mime_type("assets/bad%ZZname.png"),
            Some("image/png".to_owned())
        );
        assert_eq!(media_mime_type("https://[bad/a.png"), None);
        assert_eq!(media_mime_type("README"), None);
        assert_eq!(media_mime_type("data:text/plain,hello"), None);
    }

    #[test]
    fn derives_media_kind_and_workspace_preview_paths() {
        assert_eq!(media_kind_from_path("a/photo.png"), Some("image"));
        assert_eq!(media_kind_from_path("a/movie.mp4"), Some("video"));
        assert_eq!(media_kind_from_path("a/song.flac"), Some("audio"));
        assert_eq!(media_kind_from_path("a/readme.txt"), None);
        assert_eq!(media_kind_from_path("a/song.unknown"), None);

        assert!(is_workspace_image_preview_path("images/Photo.JPEG"));
        assert!(is_workspace_image_preview_path("images/icon.ico"));
        assert!(!is_workspace_image_preview_path("images/photo.txt"));
        assert!(!is_workspace_image_preview_path("images/photo.png.bak"));

        assert!(is_workspace_audio_preview_path("audio/Song.MP3"));
        assert!(is_workspace_audio_preview_path("audio/loop.webm-audio"));
        assert!(!is_workspace_audio_preview_path("audio/song.mp3.bak"));
        assert!(!is_workspace_audio_preview_path("audio/noextension"));
        assert!(!is_workspace_audio_preview_path("audio/song.txt"));
    }

    #[test]
    fn exports_the_workspace_image_preview_extensions() {
        assert_eq!(
            WORKSPACE_IMAGE_PREVIEW_EXTENSIONS,
            [
                ".apng", ".avif", ".bmp", ".gif", ".ico", ".heic", ".heif", ".jfif", ".jpeg",
                ".jpg", ".png", ".svg", ".tif", ".tiff", ".webp",
            ]
        );
        assert_eq!(
            IMAGE_MIME_TYPE_BY_EXTENSION,
            [
                (".apng", "image/apng"),
                (".avif", "image/avif"),
                (".bmp", "image/bmp"),
                (".heic", "image/heic"),
                (".heif", "image/heif"),
                (".gif", "image/gif"),
                (".ico", "image/x-icon"),
                (".jfif", "image/jpeg"),
                (".jpeg", "image/jpeg"),
                (".jpg", "image/jpeg"),
                (".png", "image/png"),
                (".svg", "image/svg+xml"),
                (".tif", "image/tiff"),
                (".tiff", "image/tiff"),
                (".webp", "image/webp"),
            ]
        );
        assert_eq!(audio_mime_type_from_extension(".m4b"), Some("audio/mp4"));
        assert_eq!(audio_mime_type_from_extension(".m4r"), Some("audio/mp4"));
        assert!(is_workspace_image_preview_path("images/animation.APNG"));
        assert!(is_workspace_image_preview_path("images/photo.JFIF"));
    }
}
