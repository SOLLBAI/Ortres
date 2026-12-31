//! Reads and checks one file, from `composerAttachmentFiles.ts`. It may take long: run it off
//! the window's thread. Images go out as they are; the web app also makes large ones smaller.

use std::path::{Path, PathBuf};

use ortres_shared::image::{image_mime_type, is_svg_attachment};
use ortres_shared::media_preview::media_mime_type;
use ortres_shared::video::video_mime_type;

use super::strings as copy;

/// `PROVIDER_SEND_TURN_MAX_IMAGE_BYTES`
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

/// Something the user added.
pub enum Source {
    Path(PathBuf),
    /// An image from the clipboard.
    Image {
        mime_type: &'static str,
        bytes: Vec<u8>,
    },
    PastedText {
        name: String,
        text: String,
    },
}

impl Source {
    pub fn name(&self) -> String {
        match self {
            Self::Path(path) => file_name(path),
            Self::Image { mime_type, .. } => {
                format!("image.{}", mime_type.rsplit('/').next().unwrap_or("png"))
            }
            Self::PastedText { name, .. } => name.clone(),
        }
    }
}

/// A file that is ready to send.
#[derive(Debug, PartialEq)]
pub struct Prepared {
    pub is_image: bool,
    pub name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub pasted_text: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Image(&'static str),
    UnsupportedImage,
    File(String),
}

/// `classifyComposerAttachmentFile` and `composerFileAttachmentMimeType`. A dropped file has no
/// type of its own, so its name decides, as the browser does.
pub(super) fn classify(name: &str) -> Kind {
    if is_svg_attachment(name, "") {
        return Kind::File("image/svg+xml".to_owned());
    }
    if let Some(mime_type) = image_mime_type(name, "") {
        return Kind::Image(mime_type);
    }
    let extension = name.rsplit_once('.').map(|(_, extension)| extension);
    if extension.is_some_and(|extension| extension.eq_ignore_ascii_case("dng")) {
        return Kind::File("image/x-adobe-dng".to_owned());
    }
    let mime_type = video_mime_type(name, "")
        .or_else(|| media_mime_type(name))
        .unwrap_or_else(|| "application/octet-stream".to_owned());
    if mime_type.starts_with("image/") {
        Kind::UnsupportedImage
    } else {
        Kind::File(mime_type)
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| "file".to_owned(), |name| name.to_string_lossy().into())
}

/// `formatAttachmentSize`
pub fn format_attachment_size(size_bytes: usize) -> String {
    let kilobytes = size_bytes.div_ceil(1024).max(1);
    if kilobytes >= 1024 {
        format!("{:.1} MB", size_bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{kilobytes} KB")
    }
}

/// `fileAttachmentTooLargeMessage`
fn too_large(name: &str, limit: u64) -> String {
    let size = if limit >= 1024 * 1024 && limit.is_multiple_of(1024 * 1024) {
        format!("{} MB", limit / (1024 * 1024))
    } else if limit >= 1024 && limit.is_multiple_of(1024) {
        format!("{} KB", limit / 1024)
    } else {
        format!("{limit} bytes")
    };
    format!("'{name}' exceeds the {size} attachment limit.")
}

fn read(path: &Path, name: &str, limit: u64) -> Result<Vec<u8>, String> {
    let unreadable = || format!("'{name}' is empty or could not be read.");
    let size = std::fs::metadata(path).map_err(|_| unreadable())?.len();
    if size > limit {
        return Err(too_large(name, limit));
    }
    let bytes = std::fs::read(path).map_err(|_| unreadable())?;
    if bytes.is_empty() {
        return Err(unreadable());
    }
    Ok(bytes)
}

/// `file_limit` is `None` when the server takes images only.
pub fn prepare(source: Source, file_limit: Option<u64>) -> Result<Prepared, String> {
    let name = source.name();
    let (is_image, mime_type, bytes, pasted_text) = match source {
        Source::Path(path) => match classify(&name) {
            Kind::UnsupportedImage => {
                return Err(format!(
                    "'{name}' is not a supported image type. Attach GIF, HEIC, HEIF, JPEG, PNG, or WebP images."
                ));
            }
            Kind::Image(mime_type) => {
                let bytes = read(&path, &name, MAX_IMAGE_BYTES)?;
                (true, mime_type.to_owned(), bytes, false)
            }
            Kind::File(mime_type) => {
                let limit = file_limit.ok_or_else(|| copy::NO_FILES.to_owned())?;
                (false, mime_type, read(&path, &name, limit)?, false)
            }
        },
        Source::Image { mime_type, bytes } => {
            if bytes.len() as u64 > MAX_IMAGE_BYTES {
                return Err(too_large(&name, MAX_IMAGE_BYTES));
            }
            (true, mime_type.to_owned(), bytes, false)
        }
        Source::PastedText { text, .. } => {
            let mime_type = "text/plain;charset=utf-8".to_owned();
            (false, mime_type, text.into_bytes(), true)
        }
    };
    Ok(Prepared {
        is_image,
        name,
        mime_type,
        bytes,
        pasted_text,
    })
}
