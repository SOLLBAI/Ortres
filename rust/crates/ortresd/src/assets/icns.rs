#![allow(dead_code)]
//! Port of `apps/server/src/assets/icns.ts`.

use ortres_shared::image_dimensions::read_image_dimensions;

const ICNS_HEADER_BYTES: usize = 8;
const ICNS_MAGIC: u32 = 0x69636e73;
const PNG_MAGIC: u32 = 0x89504e47;

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// `extractIcnsPng`: returns a copy of the best embedded PNG (smallest covering `min_size`, or
/// the largest below it) to avoid retaining the whole `.icns` buffer.
pub fn extract_icns_png(bytes: &[u8], min_size: u32) -> Option<Vec<u8>> {
    if bytes.len() < ICNS_HEADER_BYTES || read_u32(bytes, 0)? != ICNS_MAGIC {
        return None;
    }
    let end = (read_u32(bytes, 4)? as usize).min(bytes.len());
    let mut best: Option<(usize, usize, u32)> = None;
    let mut offset = ICNS_HEADER_BYTES;
    while offset + ICNS_HEADER_BYTES <= end {
        let length = read_u32(bytes, offset + 4)? as usize;
        if length < ICNS_HEADER_BYTES || offset + length > end {
            break;
        }
        let entry_start = offset + ICNS_HEADER_BYTES;
        let entry_end = offset + length;
        let entry = &bytes[entry_start..entry_end];
        let is_png = entry.len() >= 4 && read_u32(bytes, entry_start) == Some(PNG_MAGIC);
        offset += length;
        let width = if is_png {
            read_image_dimensions(entry).map(|dimensions| dimensions.width)
        } else {
            None
        };
        let Some(width) = width else {
            continue;
        };
        let is_better = match best {
            None => true,
            Some((_, _, best_width)) => {
                if best_width < min_size {
                    width > best_width
                } else {
                    width >= min_size && width < best_width
                }
            }
        };
        if is_better {
            best = Some((entry_start, entry_end, width));
        }
    }
    best.map(|(start, end, _)| bytes[start..end].to_vec())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn png_header(size: u32) -> Vec<u8> {
        let mut png = vec![0u8; 24];
        png[..16].copy_from_slice(&[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52,
        ]);
        png[16..20].copy_from_slice(&size.to_be_bytes());
        png[20..24].copy_from_slice(&size.to_be_bytes());
        png
    }

    fn icns(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let length = 8 + entries
            .iter()
            .map(|(_, data)| 8 + data.len())
            .sum::<usize>();
        let mut bytes = vec![0u8; length];
        bytes[..4].copy_from_slice(b"icns");
        bytes[4..8].copy_from_slice(&(length as u32).to_be_bytes());
        let mut offset = 8;
        for (entry_type, data) in entries {
            bytes[offset..offset + 4].copy_from_slice(entry_type.as_bytes());
            bytes[offset + 4..offset + 8].copy_from_slice(&((8 + data.len()) as u32).to_be_bytes());
            bytes[offset + 8..offset + 8 + data.len()].copy_from_slice(data);
            offset += 8 + data.len();
        }
        bytes
    }

    fn width_of(png: &Option<Vec<u8>>) -> Option<u32> {
        png.as_ref().and_then(|bytes| read_u32(bytes, 16))
    }

    // ---- ported TS cases ----

    #[test]
    fn picks_the_smallest_png_that_covers_the_requested_size() {
        let toc = vec![0u8; 16];
        let ic09 = png_header(512);
        let icp5 = png_header(32);
        let ic07 = png_header(128);
        let ic08 = png_header(256);
        let file = icns(&[
            ("TOC ", &toc),
            ("ic09", &ic09),
            ("icp5", &icp5),
            ("ic07", &ic07),
            ("ic08", &ic08),
        ]);
        assert_eq!(width_of(&extract_icns_png(&file, 96)), Some(128));
    }

    #[test]
    fn stops_at_an_entry_whose_length_runs_past_the_file() {
        let ic07 = png_header(128);
        let ic08 = png_header(256);
        let mut file = icns(&[("ic07", &ic07), ("ic08", &ic08)]);
        file[8 + 8 + 24 + 4..8 + 8 + 24 + 8].copy_from_slice(&4096u32.to_be_bytes());
        assert_eq!(width_of(&extract_icns_png(&file, 200)), Some(128));
    }

    // ---- branch tests ----

    #[test]
    fn rejects_short_files_and_wrong_magic() {
        assert_eq!(extract_icns_png(&[], 16), None);
        assert_eq!(extract_icns_png(b"icns", 16), None);
        let mut file = icns(&[("ic07", &png_header(128))]);
        file[0] = b'x';
        assert_eq!(extract_icns_png(&file, 16), None);
    }

    #[test]
    fn caps_entries_at_the_declared_length_and_ignores_bytes_after_it() {
        let icp4 = png_header(16);
        let ic07 = png_header(128);
        let mut file = icns(&[("icp4", &icp4), ("ic07", &ic07)]);
        let declared = 8 + 8 + icp4.len();
        file[4..8].copy_from_slice(&(declared as u32).to_be_bytes());
        assert_eq!(width_of(&extract_icns_png(&file, 16)), Some(16));
    }

    #[test]
    fn stops_at_entries_smaller_than_the_header_or_non_png_entries() {
        let icp4 = png_header(16);
        let mut file = icns(&[("icp4", &icp4)]);
        // The next entry claims fewer than 8 bytes.
        let next = file.len();
        file.resize(next + 8, 0);
        file[next..next + 4].copy_from_slice(b"ic07");
        file[next + 4..next + 8].copy_from_slice(&4u32.to_be_bytes());
        assert_eq!(width_of(&extract_icns_png(&file, 16)), Some(16));

        let toc = vec![0u8; 16];
        let only_toc = icns(&[("TOC ", &toc)]);
        assert_eq!(extract_icns_png(&only_toc, 16), None);
    }

    #[test]
    fn falls_back_to_the_largest_png_below_the_minimum_and_skips_unreadable_pngs() {
        let icp4 = png_header(16);
        let icp5 = png_header(32);
        let file = icns(&[("icp4", &icp4), ("icp5", &icp5)]);
        assert_eq!(width_of(&extract_icns_png(&file, 96)), Some(32));

        let broken = png_header(0);
        let ic07 = png_header(128);
        let file = icns(&[("icp4", &broken), ("ic07", &ic07)]);
        assert_eq!(width_of(&extract_icns_png(&file, 96)), Some(128));
    }

    #[test]
    fn keeps_a_smaller_covering_png_when_a_larger_one_follows() {
        let ic07 = png_header(128);
        let ic08 = png_header(256);
        let icp5 = png_header(32);
        let file = icns(&[
            ("ic07", &ic07),
            ("ic08", &ic08),
            ("icp5", &icp5),
            ("ic09", &png_header(512)),
        ]);
        assert_eq!(width_of(&extract_icns_png(&file, 96)), Some(128));
    }
}
