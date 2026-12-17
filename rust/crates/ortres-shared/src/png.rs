pub const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

pub fn extract_png(bytes: &[u8]) -> Option<&[u8]> {
    let start = bytes
        .windows(PNG_SIGNATURE.len())
        .position(|w| w == PNG_SIGNATURE)?;
    let mut chunk = start + PNG_SIGNATURE.len();
    while chunk + 12 <= bytes.len() {
        let len_bytes = bytes.get(chunk..chunk + 4)?;
        let be = u32::from_be_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]);
        let end = (chunk as u64).checked_add(12)?.checked_add(be as u64)?;
        if end > bytes.len() as u64 {
            return None;
        }
        let end_usize = end as usize;
        let ty = bytes.get(chunk + 4..chunk + 8)?;
        if ty == b"IEND" {
            return Some(&bytes[start..end_usize]);
        }
        chunk = end_usize;
    }
    None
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
    fn extract_cases() {
        assert_eq!(extract_png(&PNG), Some(PNG.as_slice()));
        let mut with_warning = Vec::new();
        with_warning.extend_from_slice(b"WARNING: x\n");
        with_warning.extend_from_slice(&PNG);
        with_warning.extend_from_slice(&[10, 10]);
        assert_eq!(extract_png(&with_warning), Some(PNG.as_slice()));
        assert_eq!(extract_png(&PNG[..37]), None);
        assert_eq!(extract_png(&[1, 2, 3]), None);
        assert_eq!(
            extract_png(&[
                137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 1, 0, 73, 72, 68, 82, 1, 2
            ]),
            None
        );
    }
}
