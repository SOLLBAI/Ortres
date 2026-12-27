#![allow(dead_code)]

//! Port of `apps/server/src/guest/guestAttachments.ts`: which of a guest's files become
//! attachments, and which host images a guest may load.

use std::sync::LazyLock;

use ortres_paths::{is_absolute_path, is_network_path};
use ortres_provider::tool_output::is_provider_send_turn_supported_image_mime_type;
use ortres_shared::js_text::js_trim;
use ortres_shared::markdown_file_links::markdown_destination_host_path;
use ortres_shared::markdown_pipeline::chat_markdown_image_sources;
use regex::Regex;

const GUEST_MESSAGE_MAX_ATTACHMENTS: usize = 4;
const GUEST_MESSAGE_MAX_ATTACHMENT_BYTES: u64 = 10 * 1024 * 1024;

/// A file from a guest's message request, saved by the multipart parser to a temporary path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestUpload {
    pub name: String,
    pub content_type: String,
    pub path: String,
}

/// What the server learned about an upload before deciding what it may become.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedGuestUpload {
    pub name: String,
    pub content_type: String,
    pub size_bytes: u64,
    /// The first [`GUEST_UPLOAD_HEADER_BYTES`] bytes of the file.
    pub header: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestUploadRejection {
    TooManyFiles,
    TooLarge,
    UnsupportedFile,
}

impl GuestUploadRejection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TooManyFiles => "too_many_files",
            Self::TooLarge => "too_large",
            Self::UnsupportedFile => "unsupported_file",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestAttachmentKind {
    Image,
    File,
}

impl GuestAttachmentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::File => "file",
        }
    }
}

/// An attachment before it is stored and gets its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestAttachmentDraft {
    pub kind: GuestAttachmentKind,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

/// Bytes of the file the signature check reads.
pub const GUEST_UPLOAD_HEADER_BYTES: usize = 12;

/// `matchesImageSignature`: an image must be what its type says, so a renamed HTML page never
/// travels as one.
pub fn matches_image_signature(mime_type: &str, header: &[u8]) -> bool {
    match mime_type {
        "image/png" => header.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => header.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => header.starts_with(b"GIF8"),
        "image/webp" => header.starts_with(b"RIFF") && header.get(8..12) == Some(b"WEBP"),
        _ => false,
    }
}

/// `guestHostImageType`: the type of a host image a guest may ask for by path. A network path
/// never qualifies: it would make the host reach out to another machine.
pub fn guest_host_image_type(path: &str) -> Option<&'static str> {
    if !is_absolute_path(path) || is_network_path(path) {
        return None;
    }
    let extension = path.rsplit('.').next()?.to_lowercase();
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// `repliesShowImage` with its default image sources.
pub fn replies_show_image(path: &str, replies: &[&str]) -> bool {
    replies_show_image_with(
        path,
        replies,
        |reply| reply,
        |reply| chat_markdown_image_sources(reply),
    )
}

/// `repliesShowImage`: whether an agent reply shows the image at `path`, so the guest already
/// sees it. `image_sources` lets the caller reuse a reply's parse across requests.
pub fn replies_show_image_with<Reply, Sources: AsRef<[String]>>(
    path: &str,
    replies: &[Reply],
    text: impl Fn(&Reply) -> &str,
    image_sources: impl Fn(&Reply) -> Sources,
) -> bool {
    // Parsing is the slow part; a reply with no image syntax shows no image.
    replies
        .iter()
        .filter(|reply| has_image_syntax(text(reply)))
        .any(|reply| {
            image_sources(reply)
                .as_ref()
                .iter()
                .any(|source| markdown_destination_host_path(source).as_deref() == Some(path))
        })
}

pub fn has_image_syntax(text: &str) -> bool {
    text.contains("![")
        || text
            .as_bytes()
            .windows(4)
            .any(|tag| tag.eq_ignore_ascii_case(b"<img"))
}

static UNSAFE_NAME_CHARACTERS: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"[\p{Cc}\\/\u{061C}\u{200E}\u{200F}\u{202A}-\u{202E}\u{2066}-\u{2069}]").ok()
});

/// Control characters and separators would break the name in headers and on disk, and direction
/// overrides would let `invoice\u202Efdp.exe` show as a PDF.
fn safe_name(name: &str, fallback: &str) -> String {
    let Some(unsafe_characters) = &*UNSAFE_NAME_CHARACTERS else {
        return fallback.to_owned();
    };
    let replaced = unsafe_characters.replace_all(name, "_");
    let mut units = 0;
    let kept: String = js_trim(&replaced)
        .chars()
        .take_while(|character| {
            units += character.len_utf16();
            units <= 255
        })
        .collect();
    if kept.is_empty() {
        fallback.to_owned()
    } else {
        kept
    }
}

/// `classifyGuestUploads`: the attachments a guest's files become, as the owner's composer takes
/// them: supported images as images, anything else that is not an image as a file. Other image
/// types (SVG, HEIC) and empty files are refused, as are too many files or too many bytes in one
/// message.
pub fn classify_guest_uploads(
    uploads: &[InspectedGuestUpload],
) -> Result<Vec<GuestAttachmentDraft>, GuestUploadRejection> {
    if uploads.len() > GUEST_MESSAGE_MAX_ATTACHMENTS {
        return Err(GuestUploadRejection::TooManyFiles);
    }
    let total = uploads
        .iter()
        .fold(0_u64, |sum, upload| sum.saturating_add(upload.size_bytes));
    if total > GUEST_MESSAGE_MAX_ATTACHMENT_BYTES {
        return Err(GuestUploadRejection::TooLarge);
    }
    uploads.iter().map(classify_upload).collect()
}

fn classify_upload(
    upload: &InspectedGuestUpload,
) -> Result<GuestAttachmentDraft, GuestUploadRejection> {
    const UNKNOWN_TYPE: &str = "application/octet-stream";
    let essence = upload.content_type.split(';').next().unwrap_or_default();
    let mut mime_type = js_trim(essence).to_lowercase();
    if mime_type.is_empty() {
        mime_type = UNKNOWN_TYPE.to_owned();
    }
    if upload.size_bytes == 0 {
        return Err(GuestUploadRejection::UnsupportedFile);
    }
    let (kind, fallback) = if mime_type.starts_with("image/") {
        if !is_provider_send_turn_supported_image_mime_type(&mime_type)
            || !matches_image_signature(&mime_type, &upload.header)
        {
            return Err(GuestUploadRejection::UnsupportedFile);
        }
        (GuestAttachmentKind::Image, "image")
    } else {
        if mime_type.encode_utf16().count() > 100 {
            mime_type = UNKNOWN_TYPE.to_owned();
        }
        (GuestAttachmentKind::File, "file")
    };
    Ok(GuestAttachmentDraft {
        kind,
        name: safe_name(&upload.name, fallback),
        mime_type,
        size_bytes: upload.size_bytes,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\r";

    // guestAttachments.test.ts:6
    #[test]
    fn serves_only_the_images_a_reply_shows() {
        const ESCAPED: &str = "![a](/w/shot\\_1.png) ![b](/w/a&amp;b.png)";
        const ENCODED: &str = "![a](file:///w/%73hot.png) ![b](/w/sh&#111;t2.png)";
        const PNG_TYPE: Option<&str> = Some("image/png");
        for (text, path, expected) in [
            ("![a](/w/a.png)", "/w/a.png", PNG_TYPE),
            (
                "![a](</w/my shot.jpg>)",
                "/w/my shot.jpg",
                Some("image/jpeg"),
            ),
            ("![a](/w/shot(1).png)", "/w/shot(1).png", PNG_TYPE),
            (ESCAPED, "/w/shot_1.png", PNG_TYPE),
            (ESCAPED, "/w/a&b.png", PNG_TYPE),
            ("![a](file:///w/caf%c3%a9.png)", "/w/café.png", PNG_TYPE),
            (ENCODED, "/w/shot.png", PNG_TYPE),
            (ENCODED, "/w/shot2.png", PNG_TYPE),
            ("![a][r]\n\n[r]: /w/ref.png", "/w/ref.png", PNG_TYPE),
            (
                "![a](file:///w/url%20form.png)",
                "/w/url form.png",
                PNG_TYPE,
            ),
            ("![a](C:\\w\\win.png)", "C:\\w\\win.png", PNG_TYPE),
            ("![a][r]\n\n[r]: C:\\w\\ref.png", "C:/w/ref.png", PNG_TYPE),
            (
                "<picture><source media=\"(prefers-color-scheme: dark)\" srcset=\"/w/dark.png\"><img src=\"/w/light.png\"></picture>",
                "/w/dark.png",
                PNG_TYPE,
            ),
            (
                "<picture><source media=\"(prefers-color-scheme: dark)\" srcset=\"C:\\w\\dark.png\"><img src=\"C:\\w\\light.png\"></picture>",
                "C:/w/dark.png",
                PNG_TYPE,
            ),
            // Shown as a link, in code, or not at all: the guest sees no image, so none loads.
            ("[a](/w/link.png)", "/w/link.png", None),
            ("```\n![a](/w/code.png)\n```", "/w/code.png", None),
            ("`![a](/w/span.png)`", "/w/span.png", None),
            ("<!-- ![a](/w/comment.png) -->", "/w/comment.png", None),
            ("![a](/w/a.png)", "/a.png", None),
            ("![a](//host/s/x.png)", "//host/s/x.png", None),
            ("![a](\\\\host\\s\\x.png)", "\\\\host\\s\\x.png", None),
            ("![a](/w/a.svg)", "/w/a.svg", None),
            ("![a](/w/a.constructor)", "/w/a.constructor", None),
        ] {
            let served = guest_host_image_type(path).filter(|_| replies_show_image(path, &[text]));
            assert_eq!(served, expected, "{text} {path}");
        }
    }

    // The TypeScript file has no test for the functions below.
    #[test]
    fn types_only_absolute_image_paths() {
        for (path, expected) in [
            ("/w/a.JPEG", Some("image/jpeg")),
            ("/w/a.gif", Some("image/gif")),
            ("C:\\w\\a.webp", Some("image/webp")),
            ("w/a.png", None),
            ("/w/png", None),
        ] {
            assert_eq!(guest_host_image_type(path), expected, "{path}");
        }
    }

    #[test]
    fn asks_for_a_replys_sources_only_when_it_has_image_syntax() {
        let asked = std::cell::RefCell::new(Vec::new());
        let sources = |reply: &&str| {
            asked.borrow_mut().push((*reply).to_owned());
            vec!["/w/cached.png".to_owned()]
        };
        let replies = ["no image", "<IMG src=x>", "![a](b)"];
        let shows = |path| replies_show_image_with(path, &replies, |reply| *reply, sources);
        assert!(!shows("/w/other.png"));
        assert_eq!(asked.take(), ["<IMG src=x>", "![a](b)"]);
        assert!(shows("/w/cached.png"));
        assert_eq!(asked.take(), ["<IMG src=x>"]);
    }

    fn upload(
        name: &str,
        content_type: &str,
        size_bytes: u64,
        header: &[u8],
    ) -> InspectedGuestUpload {
        InspectedGuestUpload {
            name: name.to_owned(),
            content_type: content_type.to_owned(),
            size_bytes,
            header: header.to_vec(),
        }
    }

    fn classify_one(
        upload: InspectedGuestUpload,
    ) -> Result<GuestAttachmentDraft, GuestUploadRejection> {
        classify_guest_uploads(&[upload]).map(|mut drafts| drafts.remove(0))
    }

    #[test]
    fn checks_an_images_signature() {
        for (mime_type, header, expected) in [
            ("image/png", PNG, true),
            ("image/png", &PNG[..7], false),
            ("image/jpeg", b"\xff\xd8\xff\xe0", true),
            ("image/jpeg", PNG, false),
            ("image/gif", b"GIF89a", true),
            ("image/gif", b"GIF", false),
            ("image/webp", b"RIFF\0\0\0\0WEBP", true),
            ("image/webp", b"RIFF\0\0\0\0WAVE", false),
            ("image/webp", b"RIFF", false),
            ("image/svg+xml", b"<svg", false),
        ] {
            assert_eq!(
                matches_image_signature(mime_type, header),
                expected,
                "{mime_type} {header:?}"
            );
        }
    }

    #[test]
    fn takes_supported_images_as_images_and_the_rest_as_files() {
        let long_type = format!("text/{}", "x".repeat(96));
        assert_eq!(
            classify_guest_uploads(&[
                upload("a.png", " IMAGE/PNG ; x=y", 9, PNG),
                upload("a.txt", "text/plain; charset=utf-8", 1, b"a"),
                upload("b", "", 2, b"ab"),
                upload("c", &long_type, 3, b"abc"),
            ]),
            Ok([
                (GuestAttachmentKind::Image, "a.png", "image/png", 9),
                (GuestAttachmentKind::File, "a.txt", "text/plain", 1),
                (
                    GuestAttachmentKind::File,
                    "b",
                    "application/octet-stream",
                    2
                ),
                (
                    GuestAttachmentKind::File,
                    "c",
                    "application/octet-stream",
                    3
                ),
            ]
            .map(|(kind, name, mime_type, size_bytes)| GuestAttachmentDraft {
                kind,
                name: name.to_owned(),
                mime_type: mime_type.to_owned(),
                size_bytes,
            })
            .to_vec())
        );
        assert_eq!(classify_guest_uploads(&[]), Ok(Vec::new()));
        let longest_type = format!("text/{}", "x".repeat(95));
        assert_eq!(
            classify_one(upload("c", &longest_type, 3, b"abc"))
                .unwrap()
                .mime_type,
            longest_type
        );
    }

    #[test]
    fn refuses_empty_and_unsupported_files() {
        for refused in [
            upload("a.txt", "text/plain", 0, b""),
            upload("a.svg", "image/svg+xml", 4, b"<svg"),
            upload("a.heic", "image/heic", 4, b"heic"),
            upload("a.png", "image/png", 6, b"<html>"),
        ] {
            assert_eq!(
                classify_one(refused),
                Err(GuestUploadRejection::UnsupportedFile)
            );
        }
    }

    #[test]
    fn refuses_too_many_files_and_too_many_bytes() {
        let file = |size_bytes| upload("a", "text/plain", size_bytes, b"a");
        assert!(classify_guest_uploads(&vec![file(1); 4]).is_ok());
        assert_eq!(
            classify_guest_uploads(&vec![file(1); 5]),
            Err(GuestUploadRejection::TooManyFiles)
        );
        let half = GUEST_MESSAGE_MAX_ATTACHMENT_BYTES / 2;
        assert!(classify_guest_uploads(&[file(half), file(half)]).is_ok());
        assert_eq!(
            classify_guest_uploads(&[file(half), file(half + 1)]),
            Err(GuestUploadRejection::TooLarge)
        );
    }

    #[test]
    fn makes_names_safe() {
        for (name, expected) in [
            ("invoice\u{202e}fdp.exe", "invoice_fdp.exe"),
            ("../a\\b\0c\n", ".._a_b_c_"),
            ("\u{61c}\u{200e}\u{200f}\u{2066}\u{2069}\u{85}", "______"),
            (" \u{feff}a b\u{3000}", "a b"),
            ("  ", "file"),
            ("", "file"),
        ] {
            assert_eq!(safe_name(name, "file"), expected, "{name:?}");
        }
        assert_eq!(safe_name(&"a".repeat(300), "file"), "a".repeat(255));
        // The 255th UTF-16 unit would split the emoji, which is left out whole.
        let split = format!("{}🎉", "a".repeat(254));
        assert_eq!(safe_name(&split, "file"), "a".repeat(254));
    }
}
