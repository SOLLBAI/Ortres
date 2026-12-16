pub const FILE_TEXT_PREVIEW_MAX_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePreviewText {
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FilePreviewError {
    #[error("The file could not be loaded. Reconnect and try again.")]
    NotLoaded,
    #[error("This file contains binary data and cannot be shown as text.")]
    Binary,
    #[error("This file is not UTF-8 text. Open it in another app to view its contents.")]
    NotUtf8,
}

/// `decodeFilePreviewText(bytes, truncated)`.
pub fn decode_file_preview_text(
    bytes: &[u8],
    truncated: bool,
) -> Result<FilePreviewText, FilePreviewError> {
    let bounded_len = std::cmp::min(bytes.len(), FILE_TEXT_PREVIEW_MAX_BYTES);
    let bounded = &bytes[..bounded_len];
    let stream = truncated || bytes.len() > bounded_len;

    // 2. Any 0 byte in bounded -> Binary
    if bounded.contains(&0) {
        return Err(FilePreviewError::Binary);
    }

    // 3. Drop one leading BOM EF BB BF if present (TextDecoder fatal:true does)
    let without_bom = if bounded.len() >= 3 && bounded[0..3] == [0xEF, 0xBB, 0xBF] {
        &bounded[3..]
    } else {
        bounded
    };

    // 4. Strict UTF-8 with special handling for stream incomplete at end
    match std::str::from_utf8(without_bom) {
        Ok(s) => Ok(FilePreviewText {
            text: s.to_owned(),
            truncated: stream,
        }),
        Err(e) => {
            if stream && e.error_len().is_none() {
                // incomplete sequence at very end -> keep valid prefix
                let valid_up_to = e.valid_up_to();
                let valid_bytes = &without_bom[..valid_up_to];
                match std::str::from_utf8(valid_bytes) {
                    Ok(s) => Ok(FilePreviewText {
                        text: s.to_owned(),
                        truncated: stream,
                    }),
                    Err(_) => Err(FilePreviewError::NotUtf8),
                }
            } else {
                Err(FilePreviewError::NotUtf8)
            }
        }
    }
}

/// The `readFilePreviewResponse` loop: `ok` is `response.ok`; `chunks` are the body's chunks in order.
/// Stops pulling chunks once the limit is reached.
pub fn read_file_preview_chunks<I>(ok: bool, chunks: I) -> Result<FilePreviewText, FilePreviewError>
where
    I: IntoIterator,
    I::Item: AsRef<[u8]>,
{
    if !ok {
        return Err(FilePreviewError::NotLoaded);
    }
    let limit = FILE_TEXT_PREVIEW_MAX_BYTES + 1;
    let mut collected: Vec<u8> = Vec::new();
    let mut length = 0usize;
    for chunk in chunks {
        if length >= limit {
            break;
        }
        let slice = chunk.as_ref();
        let take = std::cmp::min(slice.len(), limit - length);
        collected.extend_from_slice(&slice[..take]);
        length += take;
        if length >= limit {
            break;
        }
    }
    // TS calls decodeFilePreviewText(bytes) with no explicit truncated flag -> false
    decode_file_preview_text(&collected, false)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn decode_basic() {
        let r = decode_file_preview_text(b"hi", false).unwrap();
        assert_eq!(
            r,
            FilePreviewText {
                text: "hi".to_owned(),
                truncated: false
            }
        );
        let r = decode_file_preview_text(b"", false).unwrap();
        assert_eq!(
            r,
            FilePreviewText {
                text: "".to_owned(),
                truncated: false
            }
        );
        let r = decode_file_preview_text(&[0xC3, 0xA9], false).unwrap();
        assert_eq!(
            r,
            FilePreviewText {
                text: "é".to_owned(),
                truncated: false
            }
        );
    }

    #[test]
    fn bom() {
        let r = decode_file_preview_text(&[0xEF, 0xBB, 0xBF, 0x68], false).unwrap();
        assert_eq!(
            r,
            FilePreviewText {
                text: "h".to_owned(),
                truncated: false
            }
        );
        let r = decode_file_preview_text(&[0xEF, 0xBB, 0xBF, 0x68], true).unwrap();
        assert_eq!(
            r,
            FilePreviewText {
                text: "h".to_owned(),
                truncated: true
            }
        );
    }

    #[test]
    fn binary_and_invalid() {
        assert_eq!(
            decode_file_preview_text(&[0x68, 0x00, 0x69], false),
            Err(FilePreviewError::Binary)
        );
        assert_eq!(
            decode_file_preview_text(&[0x68, 0xFF, 0x69], false),
            Err(FilePreviewError::NotUtf8)
        );
        assert_eq!(
            decode_file_preview_text(&[0xED, 0xA0, 0x80], false),
            Err(FilePreviewError::NotUtf8)
        );
    }

    #[test]
    fn incomplete_end() {
        assert_eq!(
            decode_file_preview_text(&[0x68, 0xC3], false),
            Err(FilePreviewError::NotUtf8)
        );
        let r = decode_file_preview_text(&[0x68, 0xC3], true).unwrap();
        assert_eq!(
            r,
            FilePreviewText {
                text: "h".to_owned(),
                truncated: true
            }
        );

        let r = decode_file_preview_text(&[0x61, 0xE2, 0x82], true).unwrap();
        assert_eq!(
            r,
            FilePreviewText {
                text: "a".to_owned(),
                truncated: true
            }
        );

        assert_eq!(
            decode_file_preview_text(&[0xFF, 0x61], true),
            Err(FilePreviewError::NotUtf8)
        );
    }

    #[test]
    fn split_char_at_cut() {
        // MAX + 1 bytes of 'a' with bytes MAX-1 = 0xC3 and MAX = 0xA9 (a char split by cut)
        let mut bytes = vec![b'a'; FILE_TEXT_PREVIEW_MAX_BYTES + 1];
        bytes[FILE_TEXT_PREVIEW_MAX_BYTES - 1] = 0xC3;
        bytes[FILE_TEXT_PREVIEW_MAX_BYTES] = 0xA9;
        let r = decode_file_preview_text(&bytes, false).unwrap();
        assert_eq!(r.text.len(), FILE_TEXT_PREVIEW_MAX_BYTES - 1);
        assert!(r.text.chars().all(|c| c == 'a'));
        assert!(r.truncated);
    }

    #[test]
    fn binary_past_limit_ignored_before_but_stream() {
        // MAX + 5 bytes of 'a' with a 0 at index MAX+2 (past limit)
        let mut bytes = vec![b'a'; FILE_TEXT_PREVIEW_MAX_BYTES + 5];
        bytes[FILE_TEXT_PREVIEW_MAX_BYTES + 2] = 0;
        let r = decode_file_preview_text(&bytes, false).unwrap();
        assert_eq!(r.text.len(), FILE_TEXT_PREVIEW_MAX_BYTES);
        assert!(r.truncated);
    }

    #[test]
    fn read_chunks_basic() {
        let r = read_file_preview_chunks(true, [b"h".as_slice(), b"i".as_slice()]).unwrap();
        assert_eq!(
            r,
            FilePreviewText {
                text: "hi".to_owned(),
                truncated: false
            }
        );

        assert_eq!(
            read_file_preview_chunks(false, [b"h".as_slice()]),
            Err(FilePreviewError::NotLoaded)
        );

        let r = read_file_preview_chunks(true, std::iter::empty::<&[u8]>()).unwrap();
        assert_eq!(
            r,
            FilePreviewText {
                text: "".to_owned(),
                truncated: false
            }
        );
    }

    #[test]
    fn read_chunks_limit_and_count() {
        // Chunks of MAX/2, MAX/2 and b"bcd"
        let half = FILE_TEXT_PREVIEW_MAX_BYTES / 2;
        let chunk1 = vec![b'a'; half];
        let chunk2 = vec![b'a'; half];
        let chunk3 = b"bcd".to_vec();
        let r = read_file_preview_chunks(true, [chunk1, chunk2, chunk3]).unwrap();
        assert_eq!(r.text.len(), FILE_TEXT_PREVIEW_MAX_BYTES);
        assert!(r.text.ends_with("aa"));
        assert!(r.truncated);

        // endless iterator counting pulls
        use std::cell::Cell;
        use std::rc::Rc;
        let pulls = Rc::new(Cell::new(0));
        let pulls_clone = Rc::clone(&pulls);
        let iter = std::iter::from_fn(move || {
            pulls_clone.set(pulls_clone.get() + 1);
            Some(vec![b'a'; FILE_TEXT_PREVIEW_MAX_BYTES])
        });
        let r = read_file_preview_chunks(true, iter).unwrap();
        assert_eq!(r.text.len(), FILE_TEXT_PREVIEW_MAX_BYTES);
        assert!(r.truncated);
        assert_eq!(pulls.get(), 2);
    }

    #[test]
    fn read_chunks_exact_max() {
        let half = FILE_TEXT_PREVIEW_MAX_BYTES / 2;
        let chunk1 = vec![b'a'; half];
        let chunk2 = vec![b'a'; FILE_TEXT_PREVIEW_MAX_BYTES - half];
        let r = read_file_preview_chunks(true, [chunk1, chunk2]).unwrap();
        assert_eq!(r.text.len(), FILE_TEXT_PREVIEW_MAX_BYTES);
        assert!(!r.truncated);
    }

    #[test]
    fn error_message() {
        assert_eq!(
            FilePreviewError::Binary.to_string(),
            "This file contains binary data and cannot be shown as text."
        );
    }
}
