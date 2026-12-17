pub const IMAGE_ATTACHMENT_MAX_EDGE: u32 = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownscalableImageMimeType {
    ImagePng,
    ImageJpeg,
}

impl DownscalableImageMimeType {
    /// `"image/png"` / `"image/jpeg"`
    pub fn as_str(self) -> &'static str {
        match self {
            DownscalableImageMimeType::ImagePng => "image/png",
            DownscalableImageMimeType::ImageJpeg => "image/jpeg",
        }
    }
}

pub fn downscalable_image_mime_type(mime_type: &str) -> Option<DownscalableImageMimeType> {
    match mime_type.to_lowercase().as_str() {
        "image/png" => Some(DownscalableImageMimeType::ImagePng),
        "image/jpeg" | "image/jpg" => Some(DownscalableImageMimeType::ImageJpeg),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSize {
    pub width: u32,
    pub height: u32,
}

fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

fn fitted_edge(edge: u32, scale: f64) -> u32 {
    let rounded = js_round(edge as f64 * scale);
    rounded.clamp(1.0, IMAGE_ATTACHMENT_MAX_EDGE as f64) as u32
}

pub fn fit_image_attachment_size(size: ImageSize) -> Option<ImageSize> {
    let longest = size.width.max(size.height);
    if longest <= IMAGE_ATTACHMENT_MAX_EDGE {
        return None;
    }
    let scale = IMAGE_ATTACHMENT_MAX_EDGE as f64 / longest as f64;
    Some(ImageSize {
        width: fitted_edge(size.width, scale),
        height: fitted_edge(size.height, scale),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn size(width: u32, height: u32) -> ImageSize {
        ImageSize { width, height }
    }

    #[test]
    fn recognizes_downscalable_mime_types() {
        assert_eq!(
            downscalable_image_mime_type("image/png"),
            Some(DownscalableImageMimeType::ImagePng)
        );
        assert_eq!(
            downscalable_image_mime_type("image/jpeg"),
            Some(DownscalableImageMimeType::ImageJpeg)
        );
        assert_eq!(
            downscalable_image_mime_type("image/jpg"),
            Some(DownscalableImageMimeType::ImageJpeg)
        );
        assert_eq!(
            downscalable_image_mime_type("IMAGE/PNG"),
            Some(DownscalableImageMimeType::ImagePng)
        );
        assert_eq!(
            downscalable_image_mime_type("Image/JPG"),
            Some(DownscalableImageMimeType::ImageJpeg)
        );
        for mime_type in ["image/gif", "image/webp", "text/plain", " image/png"] {
            assert_eq!(downscalable_image_mime_type(mime_type), None);
        }
    }

    #[test]
    fn fits_images_to_the_max_edge() {
        let cases = [
            (800, 600, None),
            (2000, 2000, None),
            (4000, 2000, Some((2000, 1000))),
            (1, 10000, Some((1, 2000))),
            (3000, 2001, Some((2000, 1334))),
            (2001, 3, Some((2000, 3))),
            (4001, 1, Some((2000, 1))),
            (2500, 1250, Some((2000, 1000))),
            (3333, 1111, Some((2000, 667))),
            (2002, 1001, Some((2000, 1000))),
            (2004, 1001, Some((2000, 999))),
        ];
        for (width, height, expected) in cases {
            let expected = expected.map(|(width, height)| size(width, height));
            assert_eq!(
                fit_image_attachment_size(size(width, height)),
                expected,
                "fit {width}x{height}"
            );
        }
    }

    #[test]
    fn returns_canonical_mime_type_strings() {
        assert_eq!(DownscalableImageMimeType::ImageJpeg.as_str(), "image/jpeg");
        assert_eq!(DownscalableImageMimeType::ImagePng.as_str(), "image/png");
    }
}
