//! Files and images on their way into a draft, from
//! `apps/web/src/components/chat/{useComposerAttachmentIntake,composerAttachmentFiles}.ts` and
//! `apps/web/src/lib/imageCompression.ts`. Everything here may take long: run it off the UI
//! thread.

use std::io::Cursor;
use std::path::Path;

use eframe::egui::ColorImage;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage};
use ortres_client::image_attachment_size::{
    IMAGE_ATTACHMENT_MAX_EDGE, ImageSize, downscalable_image_mime_type, fit_image_attachment_size,
};
use ortres_shared::image::{image_mime_type, is_svg_attachment};
use ortres_shared::media_preview::media_mime_type;
use ortres_shared::video::video_mime_type;

use super::draft::Notice;

/// `PROVIDER_SEND_TURN_MAX_ATTACHMENTS`
pub const MAX_ATTACHMENTS: usize = 100;
/// `PROVIDER_SEND_TURN_MAX_IMAGE_BYTES`
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// `PROVIDER_SEND_TURN_MAX_FILE_BYTES`
pub const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
/// `MAX_COMPRESSIBLE_SOURCE_BYTES`
const MAX_COMPRESSIBLE_SOURCE_BYTES: u64 = 50 * 1024 * 1024;
const QUALITY_STEPS: [u8; 4] = [92, 85, 78, 68];
const SCALE_STEPS: [f64; 3] = [1.0, 0.75, 0.55];
/// `MAX_DIMENSION`
const MAX_DIMENSION: u32 = IMAGE_ATTACHMENT_MAX_EDGE;
/// One decoded image may not take more memory than this.
const MAX_DECODED_BYTES: u64 = 256 * 1024 * 1024;
const THUMBNAIL_PIXELS: u32 = 128;

/// Something the user added.
pub enum Source {
    Path(std::path::PathBuf),
    /// Pixels from the clipboard.
    Pixels(std::sync::Arc<ColorImage>),
    PastedText {
        name: String,
        text: String,
    },
}

/// A file that is ready to send.
#[derive(Debug)]
pub struct Prepared {
    pub is_image: bool,
    pub name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub pasted_text: bool,
    pub thumbnail: Option<ColorImage>,
}

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Image(&'static str),
    UnsupportedImage,
    File(String),
}

/// `classifyComposerAttachmentFile` and `composerFileAttachmentMimeType`. A dropped file has no
/// type of its own, so its name decides, as the browser does.
fn classify(name: &str) -> Kind {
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
fn too_large(name: &str, limit: u64) -> Notice {
    let size = if limit >= 1024 * 1024 && limit.is_multiple_of(1024 * 1024) {
        format!("{} MB", limit / (1024 * 1024))
    } else if limit >= 1024 && limit.is_multiple_of(1024) {
        format!("{} KB", limit / 1024)
    } else {
        format!("{limit} bytes")
    };
    Notice::error("''{name}'' exceeds the {size} attachment limit.")
        .var("size", size)
        .var("name", name)
}

fn unreadable(name: &str) -> Notice {
    Notice::error("''{name}'' is empty or could not be read.").var("name", name)
}

fn unreadable_image(name: &str) -> Notice {
    Notice::error("''{name}'' could not be read as an image.").var("name", name)
}

/// Reads and checks one file. `file_limit` is `None` when the server takes images only.
pub fn prepare(source: Source, file_limit: Option<u64>) -> Result<Prepared, Notice> {
    match source {
        Source::Path(path) => {
            let name = file_name(&path);
            match classify(&name) {
                Kind::UnsupportedImage => Err(Notice::error(
                    "''{name}'' is not a supported image type. Attach GIF, HEIC, HEIF, JPEG, PNG, or WebP images.",
                )
                .var("name", name)),
                Kind::Image(mime_type) => {
                    let size = std::fs::metadata(&path).map_err(|_| unreadable_image(&name))?.len();
                    if size > MAX_COMPRESSIBLE_SOURCE_BYTES {
                        return Err(image_too_large(&name));
                    }
                    let bytes = std::fs::read(&path).map_err(|_| unreadable_image(&name))?;
                    prepare_image(name, mime_type, bytes)
                }
                Kind::File(mime_type) => {
                    let Some(limit) = file_limit else {
                        return Err(Notice::error("This server does not support file attachments."));
                    };
                    let size = std::fs::metadata(&path).map_err(|_| unreadable(&name))?.len();
                    if size > limit {
                        return Err(too_large(&name, limit));
                    }
                    let bytes = std::fs::read(&path)
                        .ok()
                        .filter(|bytes| !bytes.is_empty())
                        .ok_or_else(|| unreadable(&name))?;
                    Ok(Prepared {
                        is_image: false,
                        name,
                        mime_type,
                        bytes,
                        pasted_text: false,
                        thumbnail: None,
                    })
                }
            }
        }
        Source::Pixels(pixels) => {
            let name = "image.png".to_owned();
            let bytes = encode_pixels(&pixels).ok_or_else(|| unreadable_image(&name))?;
            prepare_image(name, "image/png", bytes)
        }
        Source::PastedText { name, text } => Ok(Prepared {
            is_image: false,
            name,
            mime_type: "text/plain;charset=utf-8".to_owned(),
            bytes: text.into_bytes(),
            pasted_text: true,
            thumbnail: None,
        }),
    }
}

/// PNG bytes of an image egui holds with premultiplied alpha.
fn encode_pixels(pixels: &ColorImage) -> Option<Vec<u8>> {
    let [width, height] = [pixels.width(), pixels.height()].map(u32::try_from);
    let raw = pixels
        .pixels()
        .iter()
        .flat_map(|pixel| pixel.to_srgba_unmultiplied())
        .collect();
    let image = image::RgbaImage::from_raw(width.ok()?, height.ok()?, raw)?;
    encode(&DynamicImage::ImageRgba8(image), ImageFormat::Png, 0)
}

fn encode(image: &DynamicImage, format: ImageFormat, quality: u8) -> Option<Vec<u8>> {
    let mut bytes = Cursor::new(Vec::new());
    if format == ImageFormat::Jpeg {
        on_white(image)
            .write_with_encoder(JpegEncoder::new_with_quality(&mut bytes, quality))
            .ok()?;
    } else {
        image.write_to(&mut bytes, format).ok()?;
    }
    Some(bytes.into_inner())
}

/// JPEG has no transparency; the web app puts white behind it.
fn on_white(image: &DynamicImage) -> RgbImage {
    let rgba = image.to_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [red, green, blue, alpha] = rgba.get_pixel(x, y).0;
        let mix = |channel: u8| {
            let alpha = u32::from(alpha);
            let mixed = (u32::from(channel) * alpha + 255 * (255 - alpha) + 127) / 255;
            u8::try_from(mixed).unwrap_or(u8::MAX)
        };
        image::Rgb([mix(red), mix(green), mix(blue)])
    })
}

fn decode(bytes: &[u8]) -> Option<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    Some(image)
}

fn image_too_large(name: &str) -> Notice {
    Notice::error("''{name}'' is too large to attach, even after compression.").var("name", name)
}

fn thumbnail(image: &DynamicImage) -> ColorImage {
    let small = image
        .thumbnail(THUMBNAIL_PIXELS, THUMBNAIL_PIXELS)
        .to_rgba8();
    let size = [small.width() as usize, small.height() as usize];
    ColorImage::from_rgba_unmultiplied(size, small.as_raw())
}

/// `compressImageToByteLimit`: at most 2000 pixels on a side for PNG and JPEG, then smaller
/// JPEGs until the file fits the limit.
fn prepare_image(name: String, mime_type: &str, bytes: Vec<u8>) -> Result<Prepared, Notice> {
    let mut image = decode(&bytes).ok_or_else(|| unreadable_image(&name))?;
    let mut prepared = Prepared {
        is_image: true,
        thumbnail: Some(thumbnail(&image)),
        name,
        mime_type: mime_type.to_owned(),
        bytes,
        pasted_text: false,
    };
    let size = ImageSize {
        width: image.width(),
        height: image.height(),
    };
    if downscalable_image_mime_type(mime_type).is_some()
        && let Some(fitted) = fit_image_attachment_size(size)
    {
        image = image.resize_exact(fitted.width, fitted.height, FilterType::Triangle);
        let format = if mime_type == "image/png" {
            ImageFormat::Png
        } else {
            ImageFormat::Jpeg
        };
        prepared.bytes = encode(&image, format, QUALITY_STEPS[0])
            .ok_or_else(|| unreadable_image(&prepared.name))?;
    }
    if prepared.bytes.len() <= MAX_IMAGE_BYTES {
        return Ok(prepared);
    }
    let base = image.width().max(image.height()).min(MAX_DIMENSION);
    for scale in SCALE_STEPS {
        let edge = ((f64::from(base) * scale).round() as u32).max(1);
        let scaled = if edge < image.width().max(image.height()) {
            image.resize(edge, edge, FilterType::Triangle)
        } else {
            image.clone()
        };
        for quality in QUALITY_STEPS {
            let Some(bytes) = encode(&scaled, ImageFormat::Jpeg, quality) else {
                return Err(unreadable_image(&prepared.name));
            };
            if bytes.len() <= MAX_IMAGE_BYTES {
                prepared.bytes = bytes;
                prepared.mime_type = "image/jpeg".to_owned();
                let stem = match prepared.name.rfind('.') {
                    Some(dot) if dot > 0 => &prepared.name[..dot],
                    _ => &prepared.name,
                };
                prepared.name = format!("{stem}.jpg");
                return Ok(prepared);
            }
        }
    }
    Err(image_too_large(&prepared.name))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use eframe::egui::Color32;

    use super::*;
    use crate::i18n::I18n;

    fn message(result: Result<Prepared, Notice>) -> String {
        result.unwrap_err().text(&I18n::default())
    }

    #[test]
    fn classifies_by_name() {
        assert_eq!(classify("Ảnh.JPG"), Kind::Image("image/jpeg"));
        assert_eq!(classify("a.webp"), Kind::Image("image/webp"));
        assert_eq!(classify("a.svg"), Kind::File("image/svg+xml".to_owned()));
        assert_eq!(classify("a.bmp"), Kind::UnsupportedImage);
        assert_eq!(
            classify("notes"),
            Kind::File("application/octet-stream".to_owned())
        );
    }

    #[test]
    fn a_pasted_image_becomes_a_png_with_a_thumbnail() {
        let mut pixels = ColorImage::filled([300, 150], Color32::RED);
        pixels.pixels_mut()[0] = Color32::TRANSPARENT;
        let prepared = prepare(Source::Pixels(pixels.into()), None).unwrap();
        assert_eq!(
            (prepared.name.as_str(), prepared.mime_type.as_str()),
            ("image.png", "image/png")
        );
        let thumbnail = prepared.thumbnail.unwrap();
        assert_eq!((thumbnail.width(), thumbnail.height()), (128, 64));
        let decoded = decode(&prepared.bytes).unwrap().to_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0[3], 0);
        assert_eq!(decoded.get_pixel(1, 0).0, [255, 0, 0, 255]);
    }

    #[test]
    fn a_large_image_is_fitted_to_the_longest_edge() {
        let pixels = ColorImage::filled([2500, 1000], Color32::BLUE);
        let prepared = prepare(Source::Pixels(pixels.into()), None).unwrap();
        let decoded = decode(&prepared.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2000, 800));
    }

    #[test]
    fn an_image_over_the_byte_limit_becomes_a_smaller_jpeg() {
        let mut state = 1u32;
        let noise = RgbImage::from_fn(2000, 2000, |_, _| {
            image::Rgb([0; 3].map(|_: u8| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            }))
        });
        let bytes = encode(&DynamicImage::ImageRgb8(noise), ImageFormat::Png, 0).unwrap();
        assert!(bytes.len() > MAX_IMAGE_BYTES);
        let prepared = prepare_image("noise.png".to_owned(), "image/png", bytes).unwrap();
        assert!(prepared.bytes.len() <= MAX_IMAGE_BYTES);
        assert_eq!(
            (prepared.name.as_str(), prepared.mime_type.as_str()),
            ("noise.jpg", "image/jpeg")
        );
    }

    #[test]
    fn refuses_what_it_cannot_send_with_the_web_apps_words() {
        let folder = std::env::temp_dir().join(format!("ortres-composer-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = folder.join(name);
            std::fs::write(&path, bytes).unwrap();
            Source::Path(path)
        };
        let limit = Some(1024);
        assert_eq!(
            message(prepare(file("x.png", b"not an image"), limit)),
            "'x.png' could not be read as an image."
        );
        assert_eq!(
            message(prepare(file("x.txt", b""), limit)),
            "'x.txt' is empty or could not be read."
        );
        assert_eq!(
            message(prepare(file("{size}.txt", &[0; 1025]), limit)),
            "'{size}.txt' exceeds the 1 KB attachment limit."
        );
        assert_eq!(
            message(prepare(file("x.txt", b"a"), None)),
            "This server does not support file attachments."
        );
        assert!(message(prepare(file("x.bmp", b"a"), limit)).starts_with("'x.bmp' is not a supp"));
        assert_eq!(prepare(file("x.txt", b"a"), limit).unwrap().bytes, b"a");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn shows_sizes_like_the_web_app() {
        assert_eq!(format_attachment_size(1), "1 KB");
        assert_eq!(format_attachment_size(1_048_064), "1.0 MB");
        assert_eq!(format_attachment_size(3_500_000), "3.3 MB");
    }
}
