//! Which files a viewer may open in place, ported from `packages/shared/src/filePreview.ts`.
//! `filePreviewKind` and `decodeFilePreviewText` serve the clients and are not here.

use crate::image::{GENERIC_MIME_TYPES, base_mime_type};
use crate::media_preview::{
    audio_mime_type_from_extension, is_workspace_image_preview_path, media_mime_type_from_extension,
};
use crate::video::video_mime_type;

const BINARY_MIME_TYPES: [(&str, &str); 8] = [
    (".zip", "application/zip"),
    (".jar", "application/java-archive"),
    (".tar", "application/x-tar"),
    (".gz", "application/gzip"),
    (".tgz", "application/gzip"),
    (".sqlite", "application/vnd.sqlite3"),
    (".sqlite3", "application/vnd.sqlite3"),
    (".db", "application/vnd.sqlite3"),
];

const SQLITE_MIME_TYPES: [&str; 3] = [
    "application/vnd.sqlite3",
    "application/x-sqlite3",
    "application/x-sqlite",
];

const ARCHIVE_MIME_TYPES: [&str; 8] = [
    "application/zip",
    "application/x-zip-compressed",
    "application/java-archive",
    "application/x-java-archive",
    "application/x-tar",
    "application/gzip",
    "application/x-gzip",
    "application/x-compressed-tar",
];

const OFFICE_MIME_TYPES: [(&str, &str); 12] = [
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    ("docm", "application/vnd.ms-word.document.macroenabled.12"),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    ("xlsm", "application/vnd.ms-excel.sheet.macroenabled.12"),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    (
        "pptm",
        "application/vnd.ms-powerpoint.presentation.macroenabled.12",
    ),
    ("odt", "application/vnd.oasis.opendocument.text"),
    ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
    ("odp", "application/vnd.oasis.opendocument.presentation"),
    ("rtf", "application/rtf"),
    ("epub", "application/epub+zip"),
    ("ipynb", "application/x-ipynb+json"),
];

pub const WORKSPACE_BROWSER_PREVIEW_EXTENSIONS: [&str; 3] = [".htm", ".html", ".pdf"];

const BROWSER_MIME_TYPE_BY_EXTENSION: [(&str, &str); 3] = [
    (".htm", "text/html"),
    (".html", "text/html"),
    (".pdf", "application/pdf"),
];

const FONT_MIME_TYPE_BY_EXTENSION: [(&str, &str); 4] = [
    (".ttf", "font/ttf"),
    (".otf", "font/otf"),
    (".woff", "font/woff"),
    (".woff2", "font/woff2"),
];

fn mime_type_in(table: &[(&str, &'static str)], key: &str) -> Option<&'static str> {
    table
        .iter()
        .find(|(candidate, _)| *candidate == key)
        .map(|(_, mime_type)| *mime_type)
}

/// `"archive"`, `"sqlite"`, or `None`. A missing `mimeType` is `""`.
pub fn binary_preview_kind(name: &str, mime_type: &str) -> Option<&'static str> {
    let mime = base_mime_type(mime_type);
    if SQLITE_MIME_TYPES.contains(&mime.as_str()) {
        return Some("sqlite");
    }
    if ARCHIVE_MIME_TYPES.contains(&mime.as_str()) {
        return Some("archive");
    }
    if !mime.is_empty() && !GENERIC_MIME_TYPES.contains(&mime.as_str()) && mime != "text/plain" {
        return None;
    }
    let extension = name.get(name.rfind('.')?..)?.to_lowercase();
    match mime_type_in(&BINARY_MIME_TYPES, &extension)? {
        "application/vnd.sqlite3" => Some("sqlite"),
        _ => Some("archive"),
    }
}

/// An `OfficePreviewKind`. A missing `mimeType` is `""`.
pub fn office_preview_kind(name: &str, mime_type: &str) -> Option<&'static str> {
    let mime = base_mime_type(mime_type);
    if mime == "text/rtf" {
        return Some("rtf");
    }
    let name = name.to_lowercase();
    let generic =
        mime.is_empty() || GENERIC_MIME_TYPES.contains(&mime.as_str()) || mime == "text/plain";
    OFFICE_MIME_TYPES
        .iter()
        .find(|(kind, office_mime)| {
            mime == *office_mime
                || ((generic || (*kind == "ipynb" && mime == "application/json"))
                    && name
                        .strip_suffix(kind)
                        .is_some_and(|rest| rest.ends_with('.')))
        })
        .map(|(kind, _)| *kind)
}

pub fn is_workspace_font_preview_path(path: &str) -> bool {
    has_preview_extension(
        path,
        FONT_MIME_TYPE_BY_EXTENSION.map(|(extension, _)| extension),
    )
}

pub fn host_preview_mime_type_from_extension(extension: &str) -> Option<String> {
    let name = extension.strip_prefix('.')?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return None;
    }
    let lower = extension.to_ascii_lowercase();
    media_mime_type_from_extension(extension).or_else(|| {
        audio_mime_type_from_extension(extension)
            .or_else(|| mime_type_in(&BROWSER_MIME_TYPE_BY_EXTENSION, &lower))
            .or_else(|| mime_type_in(&FONT_MIME_TYPE_BY_EXTENSION, &lower))
            .or_else(|| mime_type_in(&BINARY_MIME_TYPES, &lower))
            .or_else(|| mime_type_in(&OFFICE_MIME_TYPES, &lower[1..]))
            .map(str::to_owned)
    })
}

fn has_preview_extension<const N: usize>(path: &str, extensions: [&str; N]) -> bool {
    let literal_path = path.to_lowercase();
    extensions
        .iter()
        .any(|extension| literal_path.ends_with(extension))
}

pub fn is_workspace_browser_preview_path(path: &str) -> bool {
    has_preview_extension(path, WORKSPACE_BROWSER_PREVIEW_EXTENSIONS)
}

/// File viewers receive literal filesystem paths, not Markdown URLs.
pub fn is_workspace_video_preview_path(path: &str) -> bool {
    video_mime_type(path, "").is_some()
}

pub fn is_workspace_preview_entry_path(path: &str) -> bool {
    is_workspace_browser_preview_path(path)
        || is_workspace_image_preview_path(path)
        || is_workspace_font_preview_path(path)
        || office_preview_kind(path, "").is_some()
        || binary_preview_kind(path, "").is_some()
}

pub const PROJECT_FAVICON_FALLBACK_MARKER: &str = "project-favicon-missing";

/// `isProjectFaviconPath` of `packages/shared/src/projectFavicon.ts`.
pub fn is_project_favicon_path(path: &str) -> bool {
    is_workspace_image_preview_path(path) || path.to_lowercase().ends_with(".icns")
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const GENERIC: [&str; 6] = [
        "",
        "application/octet-stream",
        "binary/octet-stream",
        "application/unknown",
        " APPLICATION/UNKNOWN ; charset=utf-8",
        "text/plain",
    ];

    fn host(extension: &str) -> Option<String> {
        host_preview_mime_type_from_extension(extension)
    }

    #[test]
    fn recognizes_binary_preview() {
        for (extension, kind, mime_type) in [
            ("zip", "archive", "application/zip"),
            ("jar", "archive", "application/java-archive"),
            ("tar", "archive", "application/x-tar"),
            ("gz", "archive", "application/gzip"),
            ("tgz", "archive", "application/gzip"),
            ("sqlite", "sqlite", "application/vnd.sqlite3"),
            ("sqlite3", "sqlite", "application/vnd.sqlite3"),
            ("db", "sqlite", "application/vnd.sqlite3"),
        ] {
            let name = format!("files#draft/sample.{}", extension.to_uppercase());
            for generic in GENERIC {
                assert_eq!(binary_preview_kind(&name, generic), Some(kind));
            }
            assert_eq!(binary_preview_kind("download", mime_type), Some(kind));
            assert!(is_workspace_preview_entry_path(&name));
            assert!(!is_workspace_preview_entry_path(&format!(
                "{name}?download=1"
            )));
            assert_eq!(host(&format!(".{extension}")).as_deref(), Some(mime_type));
        }
    }

    #[test]
    fn recognizes_compound_archives_and_mime_aliases() {
        assert_eq!(binary_preview_kind("archive.tar.gz", ""), Some("archive"));
        assert_eq!(
            binary_preview_kind("download", "application/x-gzip"),
            Some("archive")
        );
        assert_eq!(
            binary_preview_kind("download", "application/x-sqlite3"),
            Some("sqlite")
        );
        assert_eq!(
            binary_preview_kind("misleading.zip", "application/pdf"),
            None
        );
    }

    #[test]
    fn previews_fonts_through_signed_host_assets() {
        for extension in ["ttf", "otf", "woff", "woff2"] {
            let upper = format!("/tmp/sample.{}", extension.to_uppercase());
            assert!(is_workspace_font_preview_path(&upper));
            let name = format!("sample.{extension}");
            assert!(is_workspace_preview_entry_path(&name));
            assert_eq!(
                host(&format!(".{extension}")),
                Some(format!("font/{extension}"))
            );
            assert!(!is_workspace_font_preview_path(&format!(
                "{name}?download=1"
            )));
        }
    }

    #[test]
    fn recognizes_office_assets_at_literal_paths() {
        for (name, kind) in [
            ("quarterly-report.DOCX", "docx"),
            ("macro-report.docm", "docm"),
            ("finance#q4/operating-plan.xlsx", "xlsx"),
            ("budget-macro.xlsm", "xlsm"),
            ("slides?review/quarterly-review.pptx", "pptx"),
            ("deck-macro.pptm", "pptm"),
            ("notes.odt", "odt"),
            ("budget.ods", "ods"),
            ("deck.odp", "odp"),
            ("notes.rtf", "rtf"),
            ("guide.epub", "epub"),
            ("analysis.ipynb", "ipynb"),
        ] {
            for generic in GENERIC {
                assert_eq!(office_preview_kind(name, generic), Some(kind), "{name}");
            }
            assert!(is_workspace_preview_entry_path(name));
            let mime_type = host(&format!(".{kind}")).unwrap_or_default();
            assert_eq!(office_preview_kind("download", &mime_type), Some(kind));
            assert_eq!(office_preview_kind(name, "application/zip"), None);
        }
        assert_eq!(office_preview_kind("a", " TEXT/RTF; x"), Some("rtf"));
        assert_eq!(
            office_preview_kind("a.ipynb", "application/json"),
            Some("ipynb")
        );
        assert_eq!(office_preview_kind("docx", ""), None);
    }

    #[test]
    fn rejects_non_preview_paths() {
        for path in [
            "image.png.ts",
            "image.png#notes.txt",
            "image%2Epng",
            "report.docx#notes.txt",
            "report.xlsx?download=1",
            "slides%2Epptx",
            "guide.epub?download=1",
            "analysis.ipynb#notes.txt",
            "report.odt.ts",
            "slides.ppt",
            "clip.mp4",
            "tone.wav",
        ] {
            assert!(!is_workspace_preview_entry_path(path), "{path}");
        }
        for path in [
            "picture.bmp",
            "photo.heic",
            "photo.heif",
            "scan.tif",
            "scan.TIFF",
        ] {
            assert!(is_workspace_preview_entry_path(path), "{path}");
        }
        assert!(is_workspace_video_preview_path("folder.d/clip.MP4"));
        assert!(!is_workspace_video_preview_path("clip.ts"));
    }

    #[test]
    fn serves_audio_in_place_from_the_host_like_video_and_browser_documents() {
        for (extension, mime_type) in [
            (".m4a", Some("audio/mp4")),
            (".weba", Some("audio/webm")),
            (".mp4", Some("video/mp4")),
            (".HTML", Some("text/html")),
            (".txt", None),
            (".constructor", None),
            (".toString", None),
            (".__proto__", None),
            (".", None),
            ("", None),
            ("pdf", None),
            (".webm-audio", Some("audio/webm")),
        ] {
            assert_eq!(host(extension).as_deref(), mime_type, "{extension}");
        }
    }
}
