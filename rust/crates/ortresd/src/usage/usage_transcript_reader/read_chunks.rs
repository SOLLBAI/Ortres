#![allow(dead_code)]
//! Port of `apps/server/src/usage/usageTranscriptReader.ts` lines 305–481.
//!
//! A `.jsonl.zst` file is decoded as it is read, one chunk at a time, so its decoded size never
//! has to fit in memory. A line in it is held to the same threshold as in a plain file.

use std::io::{BufReader, Read};

use ruzstd::decoding::{FrameDecoder, StreamingDecoder};
use serde_json::Value;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};

use super::{
    CARRIAGE_RETURN, GUARD_LENGTH, NEWLINE, READ_CHUNK_BYTES, STREAMING_THRESHOLD_BYTES,
    SelectedFields, TranscriptParsePosition, TranscriptParseResult, fnv1a, guard_matches,
    read_window, select_usage_fields,
};
use crate::agent_session_json::{TranscriptJsonReader, create_transcript_json_reader};
use crate::usage_records::UsageRecord;

/// `TranscriptUsageFormat.state`. `encode` and `decode` are the two sides of its `schema`.
pub struct TranscriptUsageState<State> {
    pub initial: fn() -> State,
    pub decode: fn(&Value) -> Option<State>,
    pub encode: fn(&State) -> Value,
}

/// `TranscriptUsageFormat`. A parser returns `None` for what only Node reads the same way.
pub struct TranscriptUsageFormat<State> {
    pub select_fields: SelectedFields,
    /// ASCII markers must match every relevant line, including state-only updates.
    pub usage_markers: &'static [&'static str],
    pub parse_line: fn(&str, &mut State) -> Option<Vec<UsageRecord>>,
    /// The first argument is `None` when the projected line was not complete JSON.
    pub parse_projected: fn(Option<&Value>, &mut State) -> Option<Vec<UsageRecord>>,
    /// Timestamps of malformed or inconsistent usage records, including skipped records.
    pub read_malformed_records: Option<fn(&State) -> Vec<i64>>,
    /// Absent means every line stands alone.
    pub state: Option<TranscriptUsageState<State>>,
}

/// How `read_transcript_records` ends without a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadTranscriptFailure {
    /// TypeScript's `null`; caching it as empty would hide usage until size/mtime changes.
    Unreadable,
    /// Node must read this file.
    Deferred,
}

/// Match ASCII markers as raw bytes: UTF-8 cannot false-match them mid-sequence, and no line string
/// is allocated.
pub fn transcript_line_gate<'a>(markers: &'a [&'a str]) -> impl Fn(&[u8]) -> bool + 'a {
    move |line| {
        markers.iter().any(|marker| {
            let marker = marker.as_bytes();
            line.windows(marker.len()).any(|window| window == marker)
        })
    }
}

/// `StringDecoder("utf8")`: holds back a character that the next write may complete.
#[derive(Default)]
pub(crate) struct StringDecoder {
    pending: Vec<u8>,
}

impl StringDecoder {
    pub(crate) fn write(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let bytes = std::mem::take(&mut self.pending);
        let mut incomplete = 0;
        if let Some(last) = bytes.utf8_chunks().last()
            && !last.invalid().is_empty()
        {
            let error = std::str::from_utf8(last.invalid());
            if error.is_err_and(|error| error.error_len().is_none()) {
                incomplete = last.invalid().len();
            }
        }
        let (complete, rest) = bytes.split_at(bytes.len() - incomplete);
        self.pending = rest.to_vec();
        String::from_utf8_lossy(complete).into_owned()
    }

    pub(crate) fn end(self) -> String {
        String::from_utf8_lossy(&self.pending).into_owned()
    }
}

/// The line being read: whole bytes, or its selected fields once it is too long to hold.
enum PendingLine {
    Buffered(Vec<u8>),
    Streaming(Box<TranscriptJsonReader>, StringDecoder),
}

/// The JSON reader's callbacks are not `Send`, so each chunk is handled without awaiting.
struct LineReader<'a, State> {
    format: &'a TranscriptUsageFormat<State>,
    streaming_threshold_bytes: usize,
    pending: PendingLine,
}

impl<State> LineReader<'_, State> {
    fn is_empty(&self) -> bool {
        matches!(&self.pending, PendingLine::Buffered(bytes) if bytes.is_empty())
    }

    fn parse_line(
        &self,
        line: &[u8],
        state: &mut State,
        out: &mut Vec<UsageRecord>,
    ) -> Result<(), ReadTranscriptFailure> {
        if !transcript_line_gate(self.format.usage_markers)(line) {
            return Ok(());
        }
        let content = line.strip_suffix(&[CARRIAGE_RETURN]).unwrap_or(line);
        let text = String::from_utf8_lossy(content);
        let records =
            (self.format.parse_line)(&text, state).ok_or(ReadTranscriptFailure::Deferred)?;
        out.extend(records);
        Ok(())
    }

    fn append(&mut self, segment: &[u8]) -> Result<(), ReadTranscriptFailure> {
        if let PendingLine::Buffered(pending) = &mut self.pending {
            if pending.len() + segment.len() <= self.streaming_threshold_bytes {
                pending.extend_from_slice(segment);
                return Ok(());
            }
            // Usage has no import-history budget; retain selected fields regardless of surrounding
            // tool payload size.
            let mut streaming = create_transcript_json_reader(
                Box::new(|_| Ok(())),
                select_usage_fields(self.format.select_fields.clone()),
                Some(usize::MAX),
                None,
            );
            let mut decoder = StringDecoder::default();
            streaming
                .write(&decoder.write(pending))
                .map_err(|_| ReadTranscriptFailure::Unreadable)?;
            self.pending = PendingLine::Streaming(Box::new(streaming), decoder);
        }
        if let PendingLine::Streaming(streaming, decoder) = &mut self.pending {
            streaming
                .write(&decoder.write(segment))
                .map_err(|_| ReadTranscriptFailure::Unreadable)?;
        }
        Ok(())
    }

    fn finish(
        &mut self,
        state: &mut State,
        out: &mut Vec<UsageRecord>,
    ) -> Result<(), ReadTranscriptFailure> {
        match std::mem::replace(&mut self.pending, PendingLine::Buffered(Vec::new())) {
            PendingLine::Buffered(line) if line.is_empty() => Ok(()),
            PendingLine::Buffered(line) => self.parse_line(&line, state, out),
            PendingLine::Streaming(mut streaming, decoder) => {
                streaming
                    .write(&decoder.end())
                    .map_err(|_| ReadTranscriptFailure::Unreadable)?;
                let projected = streaming.finish();
                let records = (self.format.parse_projected)(projected.as_ref(), state)
                    .ok_or(ReadTranscriptFailure::Deferred)?;
                out.extend(records);
                Ok(())
            }
        }
    }
}

/// Node's `ZSTD_d_windowLogMax`: a frame asking for a larger window is refused before allocating.
const MAX_WINDOW_BYTES: u64 = 1 << 27;

/// `handle.createReadStream().compose(NodeZlib.createZstdDecompress())`.
///
/// Holds one frame, as Node's stream does: bytes after it are an error, and so are a cut-off frame
/// and a wrong checksum.
pub(crate) struct ZstdFrame(Box<StreamingDecoder<BufReader<std::fs::File>, FrameDecoder>>);

impl ZstdFrame {
    pub(crate) fn open(file_path: &str) -> std::io::Result<Self> {
        let source = BufReader::with_capacity(READ_CHUNK_BYTES, std::fs::File::open(file_path)?);
        StreamingDecoder::new_with_max_window_size(source, MAX_WINDOW_BYTES)
            .map(|frame| Self(Box::new(frame)))
            .map_err(std::io::Error::other)
    }

    /// Fills `chunk` as far as the file goes; 0 is its end.
    pub(crate) fn fill(&mut self, chunk: &mut [u8]) -> std::io::Result<usize> {
        let Self(frame) = self;
        let mut filled = 0;
        while let Some(rest) = chunk.get_mut(filled..).filter(|rest| !rest.is_empty()) {
            let bytes_read = frame.read(rest)?;
            if bytes_read == 0 {
                break;
            }
            filled += bytes_read;
        }
        if filled == 0 {
            // The decoder only computes the checksum; comparing it is up to its caller.
            let stored = frame.decoder.get_checksum_from_data();
            let is_wrong = stored.is_some() && stored != frame.decoder.get_calculated_checksum();
            if is_wrong || frame.get_mut().read(&mut [0])? != 0 {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
        }
        Ok(filled)
    }
}

/// The frame while no read of it runs.
struct ZstdDecompress(Option<ZstdFrame>);

impl ZstdDecompress {
    async fn open(file_path: &str) -> std::io::Result<Self> {
        let file_path = file_path.to_string();
        let frame = blocking(move || ZstdFrame::open(&file_path)).await?;
        Ok(Self(Some(frame)))
    }

    /// Fills `buffer` as far as the file goes; 0 is its end.
    async fn read(&mut self, buffer: &mut Vec<u8>) -> std::io::Result<usize> {
        let Some(mut frame) = self.0.take() else {
            return Ok(0);
        };
        let mut chunk = std::mem::take(buffer);
        let (frame, chunk, filled) = blocking(move || {
            let filled = frame.fill(&mut chunk)?;
            Ok((frame, chunk, filled))
        })
        .await?;
        *buffer = chunk;
        self.0 = Some(frame);
        Ok(filled)
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> std::io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(std::io::Error::other)?
}

/// `readTranscriptRecords`. `streaming_threshold_bytes` is `STREAMING_THRESHOLD_BYTES` by default.
///
/// The future is not `Send`: run it on the thread that polls it.
pub async fn read_transcript_records<State: Default>(
    file_path: &str,
    format: &TranscriptUsageFormat<State>,
    resume_from: Option<&TranscriptParsePosition>,
    streaming_threshold_bytes: Option<usize>,
) -> Result<TranscriptParseResult, ReadTranscriptFailure> {
    let unreadable = |_| ReadTranscriptFailure::Unreadable;
    let mut handle = File::open(file_path).await.map_err(unreadable)?;
    let mut compressed = if file_path.ends_with(".jsonl.zst") {
        Some(ZstdDecompress::open(file_path).await.map_err(unreadable)?)
    } else {
        None
    };

    let codec = format.state.as_ref();
    let mut state = codec.map_or_else(State::default, |codec| (codec.initial)());
    let mut resumed = false;
    let mut start = 0;
    // Compressed snapshots cache a full parse; decoded byte offsets cannot resume the compressed
    // input.
    if let Some(position) =
        resume_from.filter(|position| compressed.is_none() && position.resume_offset > 0)
    {
        let saved_state = codec
            .filter(|_| !position.state.is_null())
            .and_then(|codec| (codec.decode)(&position.state));
        if (codec.is_none() || saved_state.is_some()) && guard_matches(&mut handle, position).await
        {
            if let Some(saved_state) = saved_state {
                state = saved_state;
            }
            start = position.resume_offset;
            resumed = true;
        }
    }

    let mut lines = LineReader {
        format,
        streaming_threshold_bytes: streaming_threshold_bytes.unwrap_or(STREAMING_THRESHOLD_BYTES),
        pending: PendingLine::Buffered(Vec::new()),
    };
    let mut records = Vec::new();
    let mut resume_offset = start;
    let mut scan_offset = start;
    let mut buffer = vec![0; READ_CHUNK_BYTES];
    handle
        .seek(SeekFrom::Start(start))
        .await
        .map_err(unreadable)?;
    loop {
        let bytes_read = match &mut compressed {
            Some(compressed) => compressed.read(&mut buffer).await,
            None => handle.read(&mut buffer).await,
        }
        .map_err(unreadable)?;
        if bytes_read == 0 {
            break;
        }
        let mut rest = buffer.get(..bytes_read).unwrap_or(&[]);
        while let Some(newline_index) = rest.iter().position(|byte| *byte == NEWLINE) {
            let (line, after) = rest.split_at(newline_index);
            if lines.is_empty() {
                lines.parse_line(line, &mut state, &mut records)?;
            } else {
                lines.append(line)?;
                lines.finish(&mut state, &mut records)?;
            }
            rest = after.get(1..).unwrap_or(&[]);
            resume_offset = scan_offset + (bytes_read - rest.len()) as u64;
        }
        if !rest.is_empty() {
            lines.append(rest)?;
        }
        scan_offset += bytes_read as u64;
    }

    // Parse unfinished tails against copied state so the next scan can replay from resumeOffset.
    let mut encoded_state = Value::Null;
    if let Some(codec) = codec {
        encoded_state = (codec.encode)(&state);
        state = (codec.decode)(&encoded_state).ok_or(ReadTranscriptFailure::Unreadable)?;
    }
    let mut tail_records = Vec::new();
    lines.finish(&mut state, &mut tail_records)?;

    if compressed.is_some() {
        resume_offset = 0;
    }
    let guard_length = GUARD_LENGTH.min(resume_offset);
    let mut guard_hash = 0;
    if guard_length > 0 {
        let mut window = read_window(&mut handle, resume_offset - guard_length, guard_length)
            .await
            .map_err(unreadable)?;
        window.resize(usize::try_from(guard_length).unwrap_or(0), 0);
        guard_hash = fnv1a(&window);
    }
    Ok(TranscriptParseResult {
        records,
        tail_records,
        malformed_records: format
            .read_malformed_records
            .map(|read| read(&state))
            .unwrap_or_default(),
        position: TranscriptParsePosition {
            resume_offset,
            guard_length,
            guard_hash,
            state: encoded_state,
        },
        resumed,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::SelectedFields::All;
    use super::*;
    use crate::usage_codex::CodexScanState;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use std::io::Write;
    use std::path::PathBuf;

    /// `Infinity` (buffered) and `0` (streaming) thresholds.
    const MODES: [usize; 2] = [usize::MAX, 0];

    fn claude_fields(extra: Option<&'static str>) -> SelectedFields {
        let mut fields = vec![
            ("type", All),
            ("timestamp", All),
            ("requestId", All),
            ("sessionId", All),
            ("costUSD", All),
            (
                "message",
                SelectedFields::fields([("id", All), ("model", All), ("usage", All)]),
            ),
        ];
        fields.extend(extra.map(|name| (name, All)));
        SelectedFields::Fields(fields)
    }

    fn claude() -> TranscriptUsageFormat<()> {
        TranscriptUsageFormat {
            select_fields: claude_fields(None),
            usage_markers: &["\"usage\""],
            parse_line: |line, ()| crate::usage_claude::parse_claude_line(line),
            parse_projected: |projected, ()| {
                projected.map_or(Some(Vec::new()), crate::usage_claude::parse_claude_record)
            },
            read_malformed_records: None,
            state: None,
        }
    }

    fn codex() -> TranscriptUsageFormat<CodexScanState> {
        let nested = SelectedFields::fields;
        TranscriptUsageFormat {
            select_fields: SelectedFields::Fields(vec![
                ("type", All),
                ("timestamp", All),
                (
                    "payload",
                    SelectedFields::Fields(vec![
                        ("type", All),
                        ("id", All),
                        ("session_id", All),
                        ("model_provider", All),
                        ("turn_id", All),
                        ("response_id", All),
                        ("model", All),
                        ("thread_settings", nested([("service_tier", All)])),
                        ("forked_from_id", All),
                        (
                            "source",
                            nested([(
                                "subagent",
                                nested([("thread_spawn", nested([("parent_thread_id", All)]))]),
                            )]),
                        ),
                        (
                            "info",
                            SelectedFields::Fields(vec![
                                ("last_token_usage", All),
                                ("total_token_usage", All),
                            ]),
                        ),
                        ("usage", All),
                    ]),
                ),
            ]),
            usage_markers: &crate::usage_codex::CODEX_USAGE_MARKERS,
            parse_line: crate::usage_codex::parse_codex_line,
            parse_projected: |projected, state| {
                projected.map_or(Some(Vec::new()), |projected| {
                    crate::usage_codex::parse_codex_record(projected, state)
                })
            },
            read_malformed_records: Some(|state| state.malformed_timestamps().to_vec()),
            state: Some(TranscriptUsageState {
                initial: CodexScanState::default,
                decode: |value| CodexScanState::decode(value).flatten(),
                encode: CodexScanState::encode,
            }),
        }
    }

    // The TS fixtures leave the milliseconds out of these times. The Rust parsers read only the
    // `toISOString` form and hand any other back to Node, so the same instants are written that way.
    fn claude_line(id: u32, output_tokens: u32) -> String {
        json!({
            "type": "assistant",
            "timestamp": "2026-08-01T10:00:00.000Z",
            "requestId": format!("req_{id}"),
            "sessionId": "session-1",
            "message": {
                "id": format!("msg_{id}"),
                "model": "claude-fable-5",
                "usage": { "input_tokens": 10, "output_tokens": output_tokens },
            },
        })
        .to_string()
            + "\n"
    }

    fn codex_line(kind: &str, second: u32, payload: Value) -> String {
        json!({
            "type": kind,
            "timestamp": format!("2026-08-01T10:00:{second:02}.000Z"),
            "payload": payload,
        })
        .to_string()
            + "\n"
    }

    fn codex_meta_line() -> String {
        codex_line(
            "session_meta",
            0,
            json!({ "type": "session_meta", "id": "codex-session-1" }),
        )
    }

    fn codex_model_line(model: &str) -> String {
        codex_line(
            "turn_context",
            1,
            json!({ "type": "turn_context", "model": model }),
        )
    }

    fn codex_tier_line(service_tier: &str) -> String {
        codex_line(
            "event_msg",
            1,
            json!({ "type": "thread_settings_applied", "thread_settings": { "service_tier": service_tier } }),
        )
    }

    fn codex_usage_line(output_tokens: u32, second: u32) -> String {
        codex_line(
            "event_msg",
            second,
            json!({
                "type": "token_count",
                "info": { "last_token_usage": { "input_tokens": 100, "output_tokens": output_tokens } },
            }),
        )
    }

    struct Transcript {
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    impl Transcript {
        fn new(content: impl AsRef<[u8]>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("transcript.jsonl");
            std::fs::write(&path, content).unwrap();
            Self { _dir: dir, path }
        }

        fn append(&self, content: &str) {
            let mut file = std::fs::File::options()
                .append(true)
                .open(&self.path)
                .unwrap();
            file.write_all(content.as_bytes()).unwrap();
        }

        async fn read<State: Default>(
            &self,
            format: &TranscriptUsageFormat<State>,
            resume_from: Option<&TranscriptParsePosition>,
            threshold: Option<usize>,
        ) -> TranscriptParseResult {
            read_transcript_records(self.path.to_str().unwrap(), format, resume_from, threshold)
                .await
                .unwrap()
        }
    }

    fn output_tokens(records: &[UsageRecord]) -> Vec<u64> {
        let tokens = records.iter().map(|record| record.totals.output_tokens);
        #[allow(clippy::useless_conversion)]
        tokens
            .map(|tokens| u64::try_from(tokens).unwrap())
            .collect()
    }

    fn speeds(records: &[UsageRecord]) -> Vec<String> {
        records
            .iter()
            .map(|record| format!("{:?}", record.speed).to_lowercase())
            .collect()
    }

    // The plain half of "matches plain Codex records and unfinished tails through long lines".
    #[tokio::test]
    async fn reads_codex_records_and_unfinished_tails_through_long_lines() {
        for threshold in [None, Some(1024)] {
            let padding = json!("日本語 é".repeat(128 * 1024)).to_string();
            let content = [
                codex_meta_line(),
                codex_model_line("gpt-6-astra"),
                codex_tier_line("ultrafast"),
                codex_usage_line(9, 5).replace(
                    "\"payload\":",
                    &format!("\"padding\":{padding},\"payload\":"),
                ),
                codex_usage_line(13, 6)
                    .replace("\"output_tokens\":13", "\"output_tokens\":\"invalid\""),
                codex_usage_line(21, 8).trim_end().to_owned(),
            ]
            .concat();
            let read = Transcript::new(content)
                .read(&codex(), None, threshold)
                .await;
            assert_eq!(output_tokens(&read.records), [9]);
            assert_eq!(output_tokens(&read.tail_records), [21]);
            assert_eq!(read.malformed_records.len(), 1);
            assert_eq!(speeds(&read.records), ["ultrafast"]);
            assert!(!read.resumed);
        }
    }

    fn zstd(content: impl AsRef<[u8]>) -> Vec<u8> {
        ruzstd::encoding::compress_to_vec(
            content.as_ref(),
            ruzstd::encoding::CompressionLevel::Fastest,
        )
    }

    // TS: "matches plain Codex records and unfinished tails through long lines ($parser)"
    #[tokio::test]
    async fn matches_plain_codex_records_and_unfinished_tails_through_long_lines() {
        let padding = serde_json::to_string(&"日本語 é".repeat(128 * 1024)).unwrap();
        let content = [
            codex_meta_line(),
            codex_model_line("gpt-6-astra"),
            codex_tier_line("ultrafast"),
            codex_usage_line(9, 5).replace(
                "\"payload\":",
                &format!("\"padding\":{padding},\"payload\":"),
            ),
            codex_usage_line(13, 6)
                .replace("\"output_tokens\":13", "\"output_tokens\":\"invalid\""),
            codex_usage_line(21, 8).trim_end().to_string(),
        ]
        .concat();
        for threshold in [None, Some(1024)] {
            let dir = tempfile::tempdir().unwrap();
            let plain = dir
                .path()
                .join("rollout.jsonl")
                .to_str()
                .unwrap()
                .to_string();
            let compressed = format!("{plain}.zst");
            std::fs::write(&plain, &content).unwrap();
            std::fs::write(&compressed, zstd(&content)).unwrap();

            let expected = read_transcript_records(&plain, &codex(), None, threshold)
                .await
                .unwrap();
            let actual = read_transcript_records(&compressed, &codex(), None, threshold)
                .await
                .unwrap();
            assert_eq!(expected.records.len(), 1);
            assert_eq!(expected.tail_records.len(), 1);
            assert_eq!(actual.records, expected.records);
            assert_eq!(actual.tail_records, expected.tail_records);
            assert_eq!(expected.malformed_records.len(), 1);
            assert_eq!(actual.malformed_records, expected.malformed_records);
            assert_eq!(speeds(&actual.records), ["ultrafast"]);
            assert!(!actual.resumed);
            assert_eq!(actual.position.resume_offset, 0);
            assert_eq!(actual.position.guard_length, 0);
        }
    }

    // TS: "ignores a prior resume position and rereads compressed rollouts from their start"
    #[tokio::test]
    async fn rereads_compressed_rollouts_from_their_start() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir
            .path()
            .join("rollout.jsonl")
            .to_str()
            .unwrap()
            .to_string();
        let content = [
            codex_meta_line(),
            codex_model_line("gpt-6-astra"),
            codex_usage_line(9, 5),
        ]
        .concat();
        std::fs::write(&plain, &content).unwrap();
        let first = read_transcript_records(&plain, &codex(), None, None)
            .await
            .unwrap();

        let compressed = format!("{plain}.zst");
        std::fs::write(&compressed, zstd(content + &codex_usage_line(21, 8))).unwrap();
        let actual = read_transcript_records(&compressed, &codex(), Some(&first.position), None)
            .await
            .unwrap();
        assert!(!actual.resumed);
        assert_eq!(output_tokens(&actual.records), [9, 21]);
        let repeated = read_transcript_records(&compressed, &codex(), Some(&actual.position), None)
            .await
            .unwrap();
        assert!(!repeated.resumed);
        assert_eq!(repeated.records, actual.records);
    }

    // TS: "returns null for zstd decoder errors rather than caching an empty parse"
    #[tokio::test]
    async fn zstd_decoder_errors_are_unreadable_rather_than_an_empty_parse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corrupt.jsonl.zst");
        let path = path.to_str().unwrap();
        let frame = zstd(claude_line(1, 5));
        // Bit 2 of the frame header descriptor: the last 4 bytes are the content's checksum.
        assert_eq!(frame[4] & 4, 4);
        let mut wrong_checksum = frame.clone();
        *wrong_checksum.last_mut().unwrap() ^= 1;
        // A frame header that asks for a 2 GB window.
        let bomb = [0x28, 0xb5, 0x2f, 0xfd, 0x00, 21 << 3, 0x01, 0x00, 0x00];
        for content in [
            b"not a zstd frame".as_slice(),
            b"",
            &frame[..frame.len() - 2],
            &[frame.as_slice(), b"more"].concat(),
            &bomb,
            &wrong_checksum,
        ] {
            std::fs::write(path, content).unwrap();
            assert_eq!(
                read_transcript_records(path, &claude(), None, None).await,
                Err(ReadTranscriptFailure::Unreadable)
            );
        }
        std::fs::write(path, frame).unwrap();
        let read = read_transcript_records(path, &claude(), None, None)
            .await
            .unwrap();
        assert_eq!(output_tokens(&read.records), [5]);
    }

    #[tokio::test]
    async fn hands_back_unported_timestamps_and_reports_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.jsonl", "a.jsonl.zst"] {
            let path = dir.path().join(name);
            assert_eq!(
                read_transcript_records(path.to_str().unwrap(), &claude(), None, None).await,
                Err(ReadTranscriptFailure::Unreadable)
            );
        }
        let without_milliseconds = claude_line(1, 5).replace(".000Z", "Z");
        let transcript = Transcript::new(without_milliseconds);
        assert_eq!(
            read_transcript_records(transcript.path.to_str().unwrap(), &claude(), None, None).await,
            Err(ReadTranscriptFailure::Deferred)
        );
    }

    #[derive(Default)]
    struct Diagnostics {
        errors: u64,
    }

    fn parse_diagnostics(
        value: Option<&Value>,
        state: &mut Diagnostics,
    ) -> Option<Vec<UsageRecord>> {
        let Some(value) = value else {
            return Some(Vec::new());
        };
        if value.get("usage") == Some(&json!("malformed")) {
            state.errors += 1;
            return Some(Vec::new());
        }
        crate::usage_claude::parse_claude_record(value)
    }

    #[tokio::test]
    async fn counts_malformed_tails_once_across_reads_and_resume() {
        let format = TranscriptUsageFormat::<Diagnostics> {
            select_fields: claude_fields(Some("usage")),
            usage_markers: &["\"usage\""],
            parse_line: |line, state| {
                parse_diagnostics(serde_json::from_str(line).ok().as_ref(), state)
            },
            parse_projected: parse_diagnostics,
            read_malformed_records: Some(|state| (0..state.errors).map(|_| 0).collect()),
            state: Some(TranscriptUsageState {
                initial: Diagnostics::default,
                decode: |value| {
                    let errors = value.get("errors")?.as_u64()?;
                    Some(Diagnostics { errors })
                },
                encode: |state| json!({ "errors": state.errors }),
            }),
        };
        for threshold in MODES {
            let malformed = json!({ "usage": "malformed" }).to_string();
            // Completed lines enter the projected parser only when they cross a stream chunk.
            let long = json!({ "usage": "malformed", "padding": "x".repeat(256 * 1024) });
            let committed = format!("{long}\n{}", claude_line(1, 5));
            let transcript = Transcript::new(format!("{committed}{malformed}"));
            let first = transcript.read(&format, None, Some(threshold)).await;
            assert_eq!(output_tokens(&first.records), [5]);
            assert_eq!(first.tail_records, []);
            assert_eq!(first.position.resume_offset, committed.len() as u64);
            assert_eq!(first.position.state, json!({ "errors": 1 }));
            assert_eq!(first.malformed_records.len(), 2);

            transcript.append(&format!("\n{}{malformed}\n", claude_line(2, 7)));
            let resumed = transcript
                .read(&format, Some(&first.position), Some(threshold))
                .await;
            assert!(resumed.resumed);
            assert_eq!(output_tokens(&resumed.records), [7]);
            assert_eq!(resumed.position.state, json!({ "errors": 3 }));
            assert_eq!(resumed.malformed_records.len(), 3);

            let full = transcript.read(&format, None, Some(threshold)).await;
            assert_eq!([first.records, resumed.records].concat(), full.records);
            assert_eq!(resumed.tail_records, full.tail_records);
            assert_eq!(resumed.position, full.position);
            assert_eq!(resumed.malformed_records, full.malformed_records);
        }
    }

    #[tokio::test]
    async fn parses_only_appended_lines_when_resuming_a_grown_file() {
        let transcript = Transcript::new(claude_line(1, 5) + &claude_line(2, 7));
        let first = transcript.read(&claude(), None, None).await;
        assert_eq!(first.records.len(), 2);
        assert!(!first.resumed);
        assert!(first.malformed_records.is_empty());

        transcript.append(&claude_line(3, 11));
        let second = transcript
            .read(&claude(), Some(&first.position), None)
            .await;
        assert!(second.resumed);
        assert_eq!(output_tokens(&second.records), [11]);
        let full = transcript.read(&claude(), None, None).await;
        assert_eq!([first.records, second.records].concat(), full.records);
    }

    #[tokio::test]
    async fn carries_the_codex_reducer_state_across_the_resume_boundary() {
        let transcript = Transcript::new(
            codex_meta_line() + &codex_model_line("gpt-5.2-codex") + &codex_tier_line("ultrafast"),
        );
        let first = transcript.read(&codex(), None, None).await;
        assert_eq!(first.records, []);
        transcript.append(&codex_usage_line(9, 5));
        let second = transcript.read(&codex(), Some(&first.position), None).await;
        assert!(second.resumed);
        assert_eq!(second.records.len(), 1);
        assert_eq!(second.records[0].model, "gpt-5.2-codex");
        assert_eq!(speeds(&second.records), ["ultrafast"]);
        assert_eq!(second.records[0].session_id, "codex-session-1");
    }

    #[tokio::test]
    async fn suppresses_a_codex_duplicate_usage_event_that_straddles_the_boundary() {
        let transcript = Transcript::new(
            codex_meta_line() + &codex_model_line("gpt-5.2-codex") + &codex_usage_line(9, 5),
        );
        let first = transcript.read(&codex(), None, None).await;
        assert_eq!(first.records.len(), 1);
        // Codex duplicates token_count at stream boundaries, including after resume points.
        transcript.append(&(codex_usage_line(9, 5) + &codex_usage_line(21, 8)));
        let second = transcript.read(&codex(), Some(&first.position), None).await;
        assert!(second.resumed);
        assert_eq!(output_tokens(&second.records), [21]);
    }

    #[tokio::test]
    async fn defers_an_unterminated_trailing_line_then_consumes_it_once_terminated() {
        let transcript = Transcript::new(claude_line(1, 5) + claude_line(2, 7).trim_end());
        let first = transcript.read(&claude(), None, None).await;
        assert_eq!(output_tokens(&first.records), [5]);
        assert_eq!(output_tokens(&first.tail_records), [7]);
        transcript.append(&format!("\n{}", claude_line(3, 11)));
        let second = transcript
            .read(&claude(), Some(&first.position), None)
            .await;
        assert!(second.resumed);
        assert_eq!(output_tokens(&second.records), [7, 11]);
        assert_eq!(second.tail_records, []);
    }

    #[tokio::test]
    async fn resumes_an_initial_codex_carried_total_tail_without_rebilling_it() {
        let event = |last: (u32, u32), total: (u32, u32)| {
            let usage = |(input, output): (u32, u32)| json!({ "input_tokens": input, "output_tokens": output });
            codex_line(
                "event_msg",
                5,
                json!({
                    "type": "token_count",
                    "info": { "last_token_usage": usage(last), "total_token_usage": usage(total) },
                }),
            )
        };
        for threshold in MODES {
            let first_line = event((100, 20), (500, 60));
            let transcript = Transcript::new(
                codex_meta_line()
                    + &codex_model_line("gpt-6-astra")
                    + &codex_tier_line("ultrafast")
                    + first_line.trim_end(),
            );
            let first = transcript.read(&codex(), None, Some(threshold)).await;
            assert_eq!(first.records, []);
            assert_eq!(output_tokens(&first.tail_records), [20]);
            assert_eq!(speeds(&first.tail_records), ["ultrafast"]);
            assert!(first.malformed_records.is_empty());

            transcript.append(&format!("\n{first_line}{}", event((10, 2), (510, 62))));
            let resumed = transcript
                .read(&codex(), Some(&first.position), Some(threshold))
                .await;
            let full = transcript.read(&codex(), None, Some(threshold)).await;
            assert!(resumed.resumed);
            assert_eq!(resumed.records, full.records);
            assert_eq!(output_tokens(&resumed.records), [20, 2]);
            assert_eq!(speeds(&resumed.records), ["ultrafast", "ultrafast"]);
            assert_eq!(resumed.tail_records, []);
            assert!(resumed.malformed_records.is_empty());
            assert_eq!(resumed.position, full.position);
        }
    }

    #[tokio::test]
    async fn bills_a_codex_request_whose_turn_was_interrupted_before_its_token_count() {
        let usage = |input: u32, output: u32| {
            json!({
                "input_tokens": input,
                "cached_input_tokens": 0,
                "cache_write_input_tokens": 0,
                "output_tokens": output,
                "reasoning_output_tokens": 0,
                "total_tokens": input + output,
            })
        };
        let line = |kind: &str, time: &str, payload: Value| {
            // Lines longer than a read chunk take the projected path when streaming.
            json!({
                "padding": "x".repeat(256 * 1024),
                "type": kind,
                "timestamp": format!("2026-11-02T10:00:{time}Z"),
                "payload": payload,
            })
            .to_string()
                + "\n"
        };
        let context = |turn: u32, time: &str| {
            line(
                "turn_context",
                time,
                json!({ "turn_id": format!("turn-{turn}"), "model": "gpt-6-sol" }),
            )
        };
        let request = |turn: u32, id: u32, time: &str, last: Value| {
            line(
                "token_usage_record",
                time,
                json!({ "turn_id": format!("turn-{turn}"), "response_id": format!("resp_{id}"), "usage": last }),
            )
        };
        let token_count = |time: &str, last: Value, total: Value| {
            line(
                "event_msg",
                time,
                json!({ "type": "token_count", "info": { "last_token_usage": last, "total_token_usage": total } }),
            )
        };
        let content = [
            line(
                "session_meta",
                "00.000",
                json!({ "id": "aborted-turn-repro", "model_provider": "openai" }),
            ),
            context(1, "00.000"),
            request(1, 1, "01.000", usage(100, 20)),
            token_count("01.001", usage(100, 20), usage(100, 20)),
            // Interrupted after this request finished: no token_count reports it.
            request(1, 2, "02.000", usage(150, 10)),
            line(
                "event_msg",
                "03.000",
                json!({ "type": "turn_aborted", "turn_id": "turn-1", "reason": "interrupted" }),
            ),
            context(2, "04.000"),
            request(2, 3, "05.000", usage(200, 30)),
            token_count("05.001", usage(200, 30), usage(450, 60)),
        ]
        .concat();
        let transcript = Transcript::new(content);
        for threshold in MODES {
            let read = transcript.read(&codex(), None, Some(threshold)).await;
            let mut outputs = output_tokens(&[read.records, read.tail_records].concat());
            outputs.sort_unstable();
            // The requests of 160, 120 and 230 total tokens.
            assert_eq!(outputs, [10, 20, 30]);
            assert!(read.malformed_records.is_empty());
        }
    }

    #[tokio::test]
    async fn re_parses_from_the_start_when_the_file_was_rewritten_or_shrank() {
        for (before, after, expected) in [
            (
                claude_line(1, 5),
                claude_line(4, 13) + &claude_line(5, 17),
                vec![13, 17],
            ),
            (
                claude_line(1, 5) + &claude_line(2, 7),
                claude_line(3, 11),
                vec![11],
            ),
        ] {
            let transcript = Transcript::new(before);
            let first = transcript.read(&claude(), None, None).await;
            std::fs::write(&transcript.path, after).unwrap();
            let second = transcript
                .read(&claude(), Some(&first.position), None)
                .await;
            assert!(!second.resumed);
            assert_eq!(output_tokens(&second.records), expected);
        }
    }

    #[tokio::test]
    async fn parses_a_line_larger_than_one_stream_chunk() {
        let padding = format!("{{\"padding\":\"{}\",", "x".repeat(512 * 1024));
        let big = claude_line(9, 42).replacen('{', &padding, 1);
        let transcript = Transcript::new(big + &claude_line(2, 7));
        let read = transcript.read(&claude(), None, None).await;
        assert_eq!(output_tokens(&read.records), [42, 7]);
    }

    #[tokio::test]
    async fn keeps_a_crlf_codex_line_whose_marker_straddles_a_stream_chunk() {
        let crlf = |line: String| line.replace('\n', "\r\n");
        let filler = |output: &str| {
            crlf(json!({ "type": "response_item", "output": output }).to_string() + "\n")
        };
        let head = crlf(codex_meta_line());
        let model_line = crlf(codex_model_line("gpt-5.2-codex"));
        let filler_bytes =
            READ_CHUNK_BYTES - head.len() - model_line.find("turn_context").unwrap() - 4;
        let padding = "é".repeat((filler_bytes - filler("").len()) / 2);
        let content = head + &filler(&padding) + &model_line + &crlf(codex_usage_line(40, 2));
        let read = Transcript::new(&content).read(&codex(), None, None).await;
        assert_eq!(read.records.len(), 1);
        assert_eq!(read.records[0].model, "gpt-5.2-codex");
        assert_eq!(read.records[0].session_id, "codex-session-1");
        assert_eq!(read.position.resume_offset, content.len() as u64);
    }

    #[test]
    fn matches_markers_beside_multi_byte_and_malformed_utf8() {
        let kinds: [&[&str]; 2] = [
            &["\"usage\""],
            &["\"token_count\"", "\"session_meta\"", "\"a.b(c)\""],
        ];
        for markers in kinds {
            let gate = transcript_line_gate(markers);
            for marker in markers {
                assert!(gate(
                    format!("{{\"text\":\"日本語 é\",{marker}:1}}").as_bytes()
                ));
                assert!(gate(
                    &[&[0xff, 0xc3], marker.as_bytes(), &[0xff, 0xc3]].concat()
                ));
                let bare = marker.trim_matches('"');
                assert!(!gate(
                    format!("{{\"text\":\"日本語 é {bare}\"}}").as_bytes()
                ));
            }
        }
    }

    #[test]
    fn decodes_characters_split_between_writes() {
        let mut decoder = StringDecoder::default();
        let mut text = decoder.write(&[b'a', 0xe2, 0x82]);
        text += &decoder.write(&[0xac, 0xff, b'b', 0xf0, 0x9f]);
        text += &decoder.end();
        assert_eq!(text, "a€\u{fffd}b\u{fffd}");
    }
}
