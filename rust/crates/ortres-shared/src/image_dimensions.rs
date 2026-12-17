#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageDimensions {
    pub width: u32,
    pub height: u32,
}

pub const IMAGE_DIMENSIONS_HEADER_BYTES: usize = 256 * 1024;

pub fn read_image_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    let dim = read_png(bytes)
        .or_else(|| read_gif(bytes))
        .or_else(|| read_webp(bytes))
        .or_else(|| read_jpeg(bytes));
    match dim {
        Some(d) if d.width > 0 && d.height > 0 => Some(d),
        _ => None,
    }
}

fn be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn le_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn le_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_png(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 24 {
        return None;
    }
    if bytes[0] != 0x89
        || bytes[1] != 0x50
        || bytes[2] != 0x4e
        || bytes[3] != 0x47
        || bytes[12] != 0x49
        || bytes[13] != 0x48
        || bytes[14] != 0x44
        || bytes[15] != 0x52
    {
        return None;
    }
    let width = be_u32(bytes, 16)?;
    let height = be_u32(bytes, 20)?;
    Some(ImageDimensions { width, height })
}

fn read_gif(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 10 {
        return None;
    }
    if bytes[0] != 0x47 || bytes[1] != 0x49 || bytes[2] != 0x46 || bytes[3] != 0x38 {
        return None;
    }
    let width = le_u16(bytes, 6)? as u32;
    let height = le_u16(bytes, 8)? as u32;
    Some(ImageDimensions { width, height })
}

fn read_webp(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 16 {
        return None;
    }
    if bytes[0] != 0x52
        || bytes[1] != 0x49
        || bytes[2] != 0x46
        || bytes[3] != 0x46
        || bytes[8] != 0x57
        || bytes[9] != 0x45
        || bytes[10] != 0x42
        || bytes[11] != 0x50
    {
        return None;
    }
    let chunk_bytes = bytes.get(12..16)?;
    let chunk = std::str::from_utf8(chunk_bytes).ok()?;
    match chunk {
        "VP8 " => {
            if bytes.len() < 30 {
                return None;
            }
            let w = (le_u16(bytes, 26)? & 0x3fff) as u32;
            let h = (le_u16(bytes, 28)? & 0x3fff) as u32;
            Some(ImageDimensions {
                width: w,
                height: h,
            })
        }
        "VP8L" => {
            if bytes.len() < 25 {
                return None;
            }
            let packed = le_u32(bytes, 21)?;
            let w = (packed & 0x3fff) + 1;
            let h = ((packed >> 14) & 0x3fff) + 1;
            Some(ImageDimensions {
                width: w,
                height: h,
            })
        }
        "VP8X" => {
            if bytes.len() < 30 {
                return None;
            }
            let b24 = bytes.get(24)?;
            let b25 = bytes.get(25)?;
            let b26 = bytes.get(26)?;
            let b27 = bytes.get(27)?;
            let b28 = bytes.get(28)?;
            let b29 = bytes.get(29)?;
            let w = (*b24 as u32) | ((*b25 as u32) << 8) | ((*b26 as u32) << 16);
            let h = (*b27 as u32) | ((*b28 as u32) << 8) | ((*b29 as u32) << 16);
            Some(ImageDimensions {
                width: w + 1,
                height: h + 1,
            })
        }
        _ => None,
    }
}

fn read_jpeg(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut offset = 2usize;
    let mut rotated = false;
    while offset + 9 <= bytes.len() {
        if bytes.get(offset)? != &0xff {
            return None;
        }
        let marker = *bytes.get(offset + 1)?;
        if marker == 0xff {
            offset += 1;
            continue;
        }
        if (0xc0..=0xcf).contains(&marker) && marker != 0xc4 && marker != 0xc8 && marker != 0xcc {
            let height = be_u16(bytes, offset + 5)? as u32;
            let width = be_u16(bytes, offset + 7)? as u32;
            return if rotated {
                Some(ImageDimensions {
                    width: height,
                    height: width,
                })
            } else {
                Some(ImageDimensions { width, height })
            };
        }
        if marker == 0xd9 || marker == 0xda {
            return None;
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            offset += 2;
            continue;
        }
        let length = be_u16(bytes, offset + 2)? as usize;
        if marker == 0xe1 && !rotated {
            rotated = exif_orientation_swaps_axes(bytes, offset + 4, offset + 2 + length);
        }
        offset += 2 + length;
    }
    None
}

fn be_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn exif_orientation_swaps_axes(bytes: &[u8], start: usize, end: usize) -> bool {
    let end = std::cmp::min(end, bytes.len());
    if end < start || end - start < 14 {
        return false;
    }
    if bytes.get(start..start + 4) != Some(b"Exif") {
        return false;
    }
    let tiff = start + 6;
    if tiff + 1 >= bytes.len() {
        return false;
    }
    let little_endian = bytes[tiff] == 0x49 && bytes.get(tiff + 1) == Some(&0x49);
    if !little_endian && !(bytes[tiff] == 0x4d && bytes.get(tiff + 1) == Some(&0x4d)) {
        return false;
    }
    let ifd_offset_bytes = if little_endian {
        le_u32(bytes, tiff + 4)
    } else {
        be_u32(bytes, tiff + 4)
    };
    let ifd_offset = match ifd_offset_bytes {
        Some(v) => v as usize,
        None => return false,
    };
    let ifd = tiff + ifd_offset;
    if ifd + 2 > end {
        return false;
    }
    let entries = match if little_endian {
        le_u16(bytes, ifd)
    } else {
        be_u16(bytes, ifd)
    } {
        Some(v) => v,
        None => return false,
    };
    for i in 0..entries {
        let entry = ifd + 2 + (i as usize) * 12;
        if entry + 12 > end {
            return false;
        }
        let tag = match if little_endian {
            le_u16(bytes, entry)
        } else {
            be_u16(bytes, entry)
        } {
            Some(v) => v,
            None => return false,
        };
        if tag == 0x0112 {
            let orientation = match if little_endian {
                le_u16(bytes, entry + 8)
            } else {
                be_u16(bytes, entry + 8)
            } {
                Some(v) => v,
                None => return false,
            };
            return (5..=8).contains(&orientation);
        }
    }
    false
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const PNG: [u8; 45] = [
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 1, 0, 0, 0, 0, 200, 8,
        6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 73, 69, 78, 68, 0, 0, 0, 0,
    ];

    #[test]
    fn dimensions() {
        assert_eq!(
            read_image_dimensions(&PNG),
            Some(ImageDimensions {
                width: 256,
                height: 200
            })
        );
        assert_eq!(
            read_image_dimensions(&[0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x40, 0x01, 0xf0, 0x00]),
            Some(ImageDimensions {
                width: 320,
                height: 240
            })
        );
        // VP8
        let mut vp8 = Vec::new();
        vp8.extend_from_slice(b"RIFF");
        vp8.extend_from_slice(&[0, 0, 0, 0]);
        vp8.extend_from_slice(b"WEBP");
        vp8.extend_from_slice(b"VP8 ");
        vp8.extend_from_slice(&[0; 10]);
        vp8.extend_from_slice(&[0x80, 0xc2, 0x58, 0x02]);
        assert_eq!(
            read_image_dimensions(&vp8),
            Some(ImageDimensions {
                width: 640,
                height: 600
            })
        );
        // VP8L
        let mut vp8l = Vec::new();
        vp8l.extend_from_slice(b"RIFF");
        vp8l.extend_from_slice(&[0, 0, 0, 0]);
        vp8l.extend_from_slice(b"WEBP");
        vp8l.extend_from_slice(b"VP8L");
        vp8l.extend_from_slice(&[0, 0, 0, 0, 0x2f, 0x3f, 0x80, 0x0e, 0x00]);
        assert_eq!(
            read_image_dimensions(&vp8l),
            Some(ImageDimensions {
                width: 64,
                height: 59
            })
        );
        // VP8X
        let mut vp8x = Vec::new();
        vp8x.extend_from_slice(b"RIFF");
        vp8x.extend_from_slice(&[0, 0, 0, 0]);
        vp8x.extend_from_slice(b"WEBP");
        vp8x.extend_from_slice(b"VP8X");
        vp8x.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0x7f, 0x02, 0x00, 0xdf, 0x01, 0x00]);
        assert_eq!(
            read_image_dimensions(&vp8x),
            Some(ImageDimensions {
                width: 640,
                height: 480
            })
        );
        // JPEG
        assert_eq!(
            read_image_dimensions(&[0xff, 0xd8, 0xff, 0xc0, 0, 17, 8, 0x01, 0xe0, 0x02, 0x80, 3]),
            Some(ImageDimensions {
                width: 640,
                height: 480
            })
        );
        // JPEG EXIF orientation 6
        let jpeg_exif = [
            255, 216, 255, 225, 0, 34, 69, 120, 105, 102, 0, 0, 73, 73, 42, 0, 8, 0, 0, 0, 1, 0,
            18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0, 255, 192, 0, 17, 8, 1, 224, 2, 128, 3,
        ];
        assert_eq!(
            read_image_dimensions(&jpeg_exif),
            Some(ImageDimensions {
                width: 480,
                height: 640
            })
        );
        let mut jpeg_exif_3 = jpeg_exif;
        jpeg_exif_3[30] = 3;
        assert_eq!(
            read_image_dimensions(&jpeg_exif_3),
            Some(ImageDimensions {
                width: 640,
                height: 480
            })
        );
        assert_eq!(
            read_image_dimensions(&[
                0xff, 0xd8, 0xff, 0xc4, 0, 4, 1, 2, 0xff, 0xc0, 0, 17, 8, 0x01, 0xe0, 0x02, 0x80, 3
            ]),
            Some(ImageDimensions {
                width: 640,
                height: 480
            })
        );
        assert_eq!(
            read_image_dimensions(&[
                0xff, 0xd8, 0xff, 0xda, 0, 4, 1, 2, 0xff, 0xc0, 0, 17, 8, 0x01, 0xe0, 0x02, 0x80, 3
            ]),
            None
        );
        assert_eq!(
            read_image_dimensions(&[
                0xff, 0xd8, 0xff, 0xff, 0xd0, 0xff, 0xc0, 0, 17, 8, 0x01, 0xe0, 0x02, 0x80, 3
            ]),
            Some(ImageDimensions {
                width: 640,
                height: 480
            })
        );
        // PNG width 0
        assert_eq!(
            read_image_dimensions(&[
                137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 0, 0, 0, 0,
                5, 8, 6, 0, 0, 0, 0, 0, 0, 0
            ]),
            None
        );
        let bytes: Vec<u8> = (1..=30).collect();
        assert_eq!(read_image_dimensions(&bytes), None);
        assert_eq!(read_image_dimensions(&[]), None);
    }
}
