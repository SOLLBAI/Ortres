#![allow(dead_code)]

//! Ported from `packages/provider-core/src/server/collectStreamText.ts`.

use futures::Stream;
use futures::StreamExt;

/// Result of collecting a Uint8 stream, mirroring `CollectedUint8StreamText`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectedUint8StreamText {
    pub text: String,
    pub truncated: bool,
    pub bytes: usize,
    pub invalid_utf8: bool,
}

/// Output of `decodeUtf8`, subset of `CollectedUint8StreamText`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedUtf8 {
    pub text: String,
    pub invalid_utf8: bool,
}

#[derive(Debug, Clone)]
struct CollectState {
    chunks: Vec<Vec<u8>>,
    bytes: usize,
    truncated: bool,
}

/// Mirrors `CollectUint8StreamInput<E>` without the error generic (Rust uses Result via Stream error handling outside).
#[derive(Debug, Clone)]
pub struct CollectUint8StreamInput<S> {
    pub stream: S,
    pub max_bytes: Option<usize>,
}

/// Input with optional truncated marker for `collectUint8StreamText`.
#[derive(Debug, Clone)]
pub struct CollectUint8StreamTextInput<S> {
    pub stream: S,
    pub max_bytes: Option<usize>,
    pub truncated_marker: Option<String>,
}

pub fn decode_utf8(bytes: &[u8]) -> DecodedUtf8 {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let invalid_utf8 = std::str::from_utf8(bytes).is_err();
    DecodedUtf8 { text, invalid_utf8 }
}

/// Synchronous fold logic extracted from `collectUint8StreamChunks`.
///
/// Takes an iterator of chunks, respects `max_bytes`, and returns collected chunks,
/// total bytes, and truncated flag. After truncation it keeps draining (caller should
/// continue iterating but we stop collecting).
pub fn collect_uint8_stream_chunks_from_iter<I>(
    iter: I,
    max_bytes: Option<usize>,
) -> (Vec<Vec<u8>>, usize, bool)
where
    I: IntoIterator<Item = Vec<u8>>,
{
    let max = max_bytes.unwrap_or(usize::MAX);
    let mut state = CollectState {
        chunks: Vec::new(),
        bytes: 0,
        truncated: false,
    };

    for chunk in iter {
        if state.truncated {
            continue;
        }
        let remaining = max.saturating_sub(state.bytes);
        if remaining == 0 {
            state.truncated = true;
            continue;
        }
        let original_len = chunk.len();
        let next_chunk = if original_len > remaining {
            chunk[..remaining].to_vec()
        } else {
            chunk
        };
        let chunk_len = next_chunk.len();
        let is_truncated = original_len > remaining;
        state.chunks.push(next_chunk);
        state.bytes += chunk_len;
        if is_truncated {
            state.truncated = true;
        }
    }

    (state.chunks, state.bytes, state.truncated)
}

/// Async version for any `Stream<Item = Vec<u8>>`, mirrors the TS `collectUint8StreamChunks`.
///
/// Keeps draining after truncation; killing a child on Windows can invoke expensive taskkill.
pub async fn collect_uint8_stream_chunks<S>(
    input: CollectUint8StreamInput<S>,
) -> (Vec<Vec<u8>>, usize, bool)
where
    S: Stream<Item = Vec<u8>> + Unpin,
{
    let max = input.max_bytes.unwrap_or(usize::MAX);
    let mut state = CollectState {
        chunks: Vec::new(),
        bytes: 0,
        truncated: false,
    };
    let mut stream = input.stream;

    while let Some(chunk) = stream.next().await {
        if state.truncated {
            continue;
        }
        let remaining = max.saturating_sub(state.bytes);
        if remaining == 0 {
            state.truncated = true;
            continue;
        }
        let original_len = chunk.len();
        let next_chunk = if original_len > remaining {
            chunk[..remaining].to_vec()
        } else {
            chunk
        };
        let chunk_len = next_chunk.len();
        let is_truncated = original_len > remaining;
        state.chunks.push(next_chunk);
        state.bytes += chunk_len;
        if is_truncated {
            state.truncated = true;
        }
    }

    (state.chunks, state.bytes, state.truncated)
}

/// Mirrors `collectUint8StreamText` — decodes collected chunks and appends optional marker.
pub async fn collect_uint8_stream_text<S>(
    input: CollectUint8StreamTextInput<S>,
) -> CollectedUint8StreamText
where
    S: Stream<Item = Vec<u8>> + Unpin,
{
    let marker = input.truncated_marker.unwrap_or_default();
    let max_bytes = input.max_bytes;
    let (chunks, bytes, truncated) = collect_uint8_stream_chunks(CollectUint8StreamInput {
        stream: input.stream,
        max_bytes,
    })
    .await;

    let total_len: usize = chunks.iter().map(|c| c.len()).sum();
    let mut concat = Vec::with_capacity(total_len);
    for c in &chunks {
        concat.extend_from_slice(c);
    }
    let decoded = decode_utf8(&concat);

    let text = if truncated {
        format!("{}{}", decoded.text, marker)
    } else {
        decoded.text
    };

    CollectedUint8StreamText {
        text,
        bytes,
        truncated,
        invalid_utf8: decoded.invalid_utf8,
    }
}

/// Convenience sync version used by tests and non-stream callers.
pub fn collect_uint8_stream_text_from_iter<I>(
    iter: I,
    max_bytes: Option<usize>,
    truncated_marker: Option<&str>,
) -> CollectedUint8StreamText
where
    I: IntoIterator<Item = Vec<u8>>,
{
    let marker = truncated_marker.unwrap_or("");
    let (chunks, bytes, truncated) = collect_uint8_stream_chunks_from_iter(iter, max_bytes);
    let total_len: usize = chunks.iter().map(|c| c.len()).sum();
    let mut concat = Vec::with_capacity(total_len);
    for c in &chunks {
        concat.extend_from_slice(c);
    }
    let decoded = decode_utf8(&concat);
    let text = if truncated {
        format!("{}{}", decoded.text, marker)
    } else {
        decoded.text
    };
    CollectedUint8StreamText {
        text,
        bytes,
        truncated,
        invalid_utf8: decoded.invalid_utf8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;
    use pretty_assertions::assert_eq;

    fn enc(s: &str) -> Vec<u8> {
        s.as_bytes().to_vec()
    }

    #[tokio::test]
    async fn truncates_by_bytes_and_appends_marker_once() {
        let s = stream::iter(vec![enc("abcdef"), enc("ghij")]);
        let result = collect_uint8_stream_text(CollectUint8StreamTextInput {
            stream: s,
            max_bytes: Some(5),
            truncated_marker: Some("[truncated]".to_string()),
        })
        .await;

        assert_eq!(
            result,
            CollectedUint8StreamText {
                text: "abcde[truncated]".to_string(),
                bytes: 5,
                truncated: true,
                invalid_utf8: false,
            }
        );
    }

    #[tokio::test]
    async fn reports_invalid_utf8_separately_from_literal_replacement() {
        let invalid = collect_uint8_stream_text(CollectUint8StreamTextInput {
            stream: stream::iter(vec![vec![0x66, 0x80, 0x6f]]),
            max_bytes: None,
            truncated_marker: None,
        })
        .await;

        let literal = collect_uint8_stream_text(CollectUint8StreamTextInput {
            stream: stream::iter(vec![enc("before\u{FFFD}after")]),
            max_bytes: None,
            truncated_marker: None,
        })
        .await;

        assert_eq!(invalid.invalid_utf8, true);
        assert_eq!(invalid.text, "f\u{FFFD}o");
        assert_eq!(literal.invalid_utf8, false);
        assert_eq!(literal.text, "before\u{FFFD}after");
    }

    #[test]
    fn decode_utf8_detects_invalid() {
        let invalid = decode_utf8(&[0x66, 0x80, 0x6f]);
        assert_eq!(invalid.invalid_utf8, true);
        assert_eq!(invalid.text, "f\u{FFFD}o");

        let valid = decode_utf8("hello".as_bytes());
        assert_eq!(valid.invalid_utf8, false);
        assert_eq!(valid.text, "hello");
    }

    #[test]
    fn collect_chunks_truncation_logic() {
        let (chunks, bytes, truncated) = collect_uint8_stream_chunks_from_iter(
            vec![b"abcdef".to_vec(), b"ghij".to_vec()],
            Some(5),
        );
        assert_eq!(bytes, 5);
        assert!(truncated);
        assert_eq!(chunks, vec![b"abcde".to_vec()]);
    }

    #[test]
    fn collect_chunks_no_truncation() {
        let (chunks, bytes, truncated) =
            collect_uint8_stream_chunks_from_iter(vec![b"abc".to_vec(), b"def".to_vec()], None);
        assert_eq!(bytes, 6);
        assert!(!truncated);
        assert_eq!(chunks.len(), 2);
    }

    #[test]
    fn keeps_draining_after_truncation() {
        // After truncation we should still drain but not grow bytes
        let (chunks, bytes, truncated) = collect_uint8_stream_chunks_from_iter(
            vec![b"12345".to_vec(), b"6789".to_vec(), b"extra".to_vec()],
            Some(5),
        );
        assert_eq!(bytes, 5);
        assert!(truncated);
        assert_eq!(chunks.len(), 1);
    }
}
