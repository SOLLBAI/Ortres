#![allow(dead_code)]

//! `apps/server/src/orchestration-v2/Adapters/ClaudeTaskOutputTail.ts`.
//! The SDK withholds stdout until tool results; tail `task_started` files for live output.
//! The private Claude layout can change; failures omit live output and retain the final result.

use std::collections::HashMap;
use std::future::Future;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use tokio::sync::watch;

pub const CLAUDE_TASK_OUTPUT_POLL_MS: u64 = 250;
/// Bound discovery when Claude never writes the file.
pub const MAX_LOCATE_ATTEMPTS: usize = 40;
/// Skip ahead of fast writers; only the tail is displayed.
pub const MAX_READ_BYTES: u64 = 256 * 1024;

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| {
        matches!(
            c,
            '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
        )
    })
}

/// POSIX `path.resolve`: later absolute segments discard what came before, `.`/`..` collapse.
fn posix_resolve(parts: &[&str]) -> String {
    let mut stack: Vec<&str> = Vec::new();
    let mut absolute = false;
    for part in parts {
        if part.is_empty() {
            continue;
        }
        if part.starts_with('/') {
            stack.clear();
            absolute = true;
        }
        for segment in part.split('/') {
            match segment {
                "" | "." => {}
                ".." => match stack.last() {
                    Some(last) if *last != ".." => {
                        stack.pop();
                    }
                    _ => {
                        if !absolute {
                            stack.push("..");
                        }
                    }
                },
                other => stack.push(other),
            }
        }
    }
    let joined = stack.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    }
}

/// Claude Code's per-user temp root, or `None` where it has no uid (Windows).
pub fn claude_task_output_root(
    environment: Option<&HashMap<String, String>>,
    cwd: Option<&str>,
    platform: &str,
    uid: Option<u32>,
) -> Option<String> {
    let uid = uid?;
    // Claude Code's macOS build falls back to /tmp and ignores the TMPDIR that
    // launchd always sets. Its other builds use `os.tmpdir()`, which reads these
    // from the environment it was launched with. A relative value is relative
    // to Claude's working directory, not this server's.
    let fallback = if platform == "darwin" {
        "/tmp"
    } else {
        environment
            .and_then(|environment| environment.get("TMPDIR"))
            .filter(|value| !value.is_empty())
            .map(String::as_str)
            .or_else(|| {
                environment
                    .and_then(|environment| environment.get("TMP"))
                    .filter(|value| !value.is_empty())
                    .map(String::as_str)
            })
            .or_else(|| {
                environment
                    .and_then(|environment| environment.get("TEMP"))
                    .filter(|value| !value.is_empty())
                    .map(String::as_str)
            })
            .unwrap_or("/tmp")
    };
    let base = environment
        .and_then(|environment| environment.get("CLAUDE_CODE_TMPDIR"))
        .map(|value| js_trim(value))
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback);
    let cwd_base = match cwd {
        Some(cwd) => cwd.to_owned(),
        None if base.starts_with('/') => ".".to_owned(),
        None => match std::env::current_dir() {
            Ok(current) => current.to_string_lossy().into_owned(),
            Err(_) => ".".to_owned(),
        },
    };
    let claude = format!("claude-{uid}");
    Some(posix_resolve(&[&cwd_base, base, &claude]))
}

/// `locate`: find `<root>/<project>/<sessionId>/tasks/<taskId>.output`.
async fn locate(root: &str, session_id: &str, task_id: &str) -> Option<String> {
    let root = root.to_owned();
    let session_id = session_id.to_owned();
    let task_id = task_id.to_owned();
    tokio::task::spawn_blocking(move || locate_blocking(&root, &session_id, &task_id))
        .await
        .ok()
        .flatten()
}

fn locate_blocking(root: &str, session_id: &str, task_id: &str) -> Option<String> {
    let entries = std::fs::read_dir(root).ok()?;
    let file_name = format!("{task_id}.output");
    for entry in entries.flatten() {
        let project = entry.file_name().to_string_lossy().into_owned();
        let candidate = Path::new(root)
            .join(project)
            .join(session_id)
            .join("tasks")
            .join(&file_name);
        if candidate.exists() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

struct TextDecoder {
    pending: Vec<u8>,
    bom_checked: bool,
}

impl TextDecoder {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
            bom_checked: false,
        }
    }

    /// `decoder.decode(bytes, { stream: true })`: drop a leading UTF-8 BOM (as the default
    /// `TextDecoder` does) and keep an incomplete trailing sequence.
    fn decode_stream(&mut self, bytes: &[u8]) -> String {
        let mut data = std::mem::take(&mut self.pending);
        data.extend_from_slice(bytes);
        if !self.bom_checked {
            if data.starts_with(&[0xef, 0xbb, 0xbf]) {
                data.drain(..3);
                self.bom_checked = true;
            } else if !matches!(data.as_slice(), [] | [0xef] | [0xef, 0xbb]) {
                self.bom_checked = true;
            }
        }
        let mut out = String::new();
        let mut index = 0usize;
        loop {
            match std::str::from_utf8(&data[index..]) {
                Ok(valid) => {
                    out.push_str(valid);
                    index = data.len();
                    break;
                }
                Err(error) => {
                    let valid_up_to = error.valid_up_to();
                    if let Ok(valid) = std::str::from_utf8(&data[index..index + valid_up_to]) {
                        out.push_str(valid);
                    }
                    index += valid_up_to;
                    match error.error_len() {
                        Some(length) => {
                            out.push('\u{fffd}');
                            index += length;
                        }
                        None => break,
                    }
                }
            }
        }
        self.pending = data[index..].to_vec();
        out
    }

    /// `decoder.decode()` without `stream`: incomplete trailing bytes become one replacement.
    fn decode_final(&mut self) -> String {
        let data = std::mem::take(&mut self.pending);
        String::from_utf8_lossy(&data).into_owned()
    }
}

struct StopWatch<'a> {
    stop: &'a mut watch::Receiver<bool>,
}

impl StopWatch<'_> {
    async fn pause(&mut self) -> bool {
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(CLAUDE_TASK_OUTPUT_POLL_MS);
        loop {
            if *self.stop.borrow() {
                return true;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = deadline - now;
            tokio::select! {
                () = tokio::time::sleep(remaining) => return false,
                changed = self.stop.changed() => {
                    if changed.is_err() {
                        tokio::time::sleep(remaining).await;
                        return false;
                    }
                }
            }
        }
    }
}

/// Complete stop on tool result or turn end, then await the effect; it performs a final read before returning.
pub async fn tail_claude_task_output<F, Fut>(
    root: &str,
    session_id: &str,
    task_id: &str,
    stop: watch::Receiver<bool>,
    mut on_chunk: F,
) where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut stop = stop;
    let mut watch = StopWatch { stop: &mut stop };
    let mut file: Option<String> = None;
    let mut attempt = 0usize;
    while file.is_none() {
        file = locate(root, session_id, task_id).await;
        if file.is_some() {
            break;
        }
        if attempt + 1 >= MAX_LOCATE_ATTEMPTS || watch.pause().await {
            return;
        }
        attempt += 1;
    }
    let Some(file_path) = file else {
        return;
    };
    let mut decoder = TextDecoder::new();
    let mut offset: u64 = 0;
    let mut last = *watch.stop.borrow();
    loop {
        let size = file_size(&file_path).await.unwrap_or(offset);
        if size < offset {
            offset = 0;
            decoder = TextDecoder::new();
        }
        if size > offset {
            let start = if size - offset > MAX_READ_BYTES {
                size - MAX_READ_BYTES
            } else {
                offset
            };
            let bytes = read_range(&file_path, start, size).await;
            if let Some(bytes) = bytes {
                // Skipped output must not splice two unrelated lines together.
                let skipped = start > offset;
                let mut first = 0usize;
                if skipped {
                    // Reset partial UTF-8 bytes, and skip the rest of a code point the cut landed inside.
                    decoder = TextDecoder::new();
                    while first < bytes.len() && (bytes[first] & 0xc0) == 0x80 {
                        first += 1;
                    }
                }
                offset = start + bytes.len() as u64;
                let body = decoder.decode_stream(&bytes[first..]);
                let text = if skipped { format!("\n{body}") } else { body };
                if !text.is_empty() {
                    on_chunk(text).await;
                }
            }
        }
        if last {
            let rest = decoder.decode_final();
            if !rest.is_empty() {
                on_chunk(rest).await;
            }
            return;
        }
        last = watch.pause().await;
    }
}

async fn file_size(file_path: &str) -> Option<u64> {
    let path = file_path.to_owned();
    tokio::task::spawn_blocking(move || {
        std::fs::metadata(&path).ok().map(|metadata| metadata.len())
    })
    .await
    .ok()
    .flatten()
}

/// Open at `start` and read up to `size - start` bytes; any error drops the chunk like Node's
/// `orElseSucceed(() => Option.none())`.
async fn read_range(file_path: &str, start: u64, size: u64) -> Option<Vec<u8>> {
    let path = file_path.to_owned();
    tokio::task::spawn_blocking(move || read_range_blocking(&path, start, size))
        .await
        .ok()
        .flatten()
}

fn read_range_blocking(file_path: &str, start: u64, size: u64) -> Option<Vec<u8>> {
    let length = usize::try_from(size.checked_sub(start)?).ok()?;
    let mut file = std::fs::File::open(file_path).ok()?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buffer = vec![0u8; length];
    let mut filled = 0usize;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(_) => return None,
        }
    }
    buffer.truncate(filled);
    Some(buffer)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;
    use tokio::sync::mpsc;

    use super::*;

    const SESSION_ID: &str = "0c91bb28-9e89-4889-bd22-3de9880233d3";
    const TASK_ID: &str = "bk6xreeye";

    type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

    fn make_task_file() -> Result<(PathBuf, PathBuf, PathBuf), std::io::Error> {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "claude-task-output-{}-{unique}",
            std::process::id()
        ));
        let tasks = root
            .join("-private-tmp-project")
            .join(SESSION_ID)
            .join("tasks");
        let file = tasks.join(format!("{TASK_ID}.output"));
        std::fs::create_dir_all(&root)?;
        Ok((root, tasks, file))
    }

    async fn recv_chunk(
        receiver: &mut mpsc::UnboundedReceiver<String>,
    ) -> Result<String, std::io::Error> {
        match tokio::time::timeout(Duration::from_secs(5), receiver.recv()).await {
            Ok(Some(chunk)) => Ok(chunk),
            Ok(None) => Err(std::io::Error::other("channel closed")),
            Err(error) => Err(std::io::Error::other(error)),
        }
    }

    #[tokio::test]
    async fn follows_a_file_that_appears_after_the_task_starts_across_split_characters()
    -> TestResult {
        let (root, tasks, file) = make_task_file()?;
        let (chunks_tx, mut chunks_rx) = mpsc::unbounded_channel::<String>();
        let (stop_tx, stop_rx) = watch::channel(false);
        let root_string = root.to_string_lossy().into_owned();
        let task = tokio::spawn(async move {
            tail_claude_task_output(&root_string, SESSION_ID, TASK_ID, stop_rx, |chunk| {
                let sender = chunks_tx.clone();
                async move {
                    let _ = sender.send(chunk);
                }
            })
            .await;
        });

        std::fs::create_dir_all(&tasks)?;
        // Split the two-byte char across writes.
        let encoded = "caf\u{e9} 1\n".as_bytes();
        std::fs::write(&file, &encoded[..4])?;
        assert_eq!(recv_chunk(&mut chunks_rx).await?, "caf");

        std::fs::write(&file, encoded)?;
        assert_eq!(recv_chunk(&mut chunks_rx).await?, "\u{e9} 1\n");

        stop_tx.send_replace(true);
        assert!(task.await.is_ok());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn drops_a_split_character_when_the_file_is_truncated_and_rewritten() -> TestResult {
        let (root, tasks, file) = make_task_file()?;
        std::fs::create_dir_all(&tasks)?;
        // End the first read inside the two-byte char.
        let encoded = "caf\u{e9}".as_bytes();
        std::fs::write(&file, &encoded[..4])?;
        let (chunks_tx, mut chunks_rx) = mpsc::unbounded_channel::<String>();
        let (stop_tx, stop_rx) = watch::channel(false);
        let root_string = root.to_string_lossy().into_owned();
        let task = tokio::spawn(async move {
            tail_claude_task_output(&root_string, SESSION_ID, TASK_ID, stop_rx, |chunk| {
                let sender = chunks_tx.clone();
                async move {
                    let _ = sender.send(chunk);
                }
            })
            .await;
        });
        assert_eq!(recv_chunk(&mut chunks_rx).await?, "caf");

        std::fs::write(&file, "ok\n")?;
        stop_tx.send_replace(true);
        assert_eq!(recv_chunk(&mut chunks_rx).await?, "ok\n");
        assert!(task.await.is_ok());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn skips_ahead_when_the_command_writes_faster_than_it_is_read() -> TestResult {
        let (root, tasks, file) = make_task_file()?;
        std::fs::create_dir_all(&tasks)?;
        std::fs::write(&file, "start\n")?;
        let (chunks_tx, mut chunks_rx) = mpsc::unbounded_channel::<String>();
        let (stop_tx, stop_rx) = watch::channel(false);
        let root_string = root.to_string_lossy().into_owned();
        let task = tokio::spawn(async move {
            tail_claude_task_output(&root_string, SESSION_ID, TASK_ID, stop_rx, |chunk| {
                let sender = chunks_tx.clone();
                async move {
                    let _ = sender.send(chunk);
                }
            })
            .await;
        });
        assert_eq!(recv_chunk(&mut chunks_rx).await?, "start\n");

        // The skip lands on the second byte of a two-byte char.
        let huge = format!("start\n{}\u{e9}\nend.\n", "\u{e9}\n".repeat(1_000_000));
        std::fs::write(&file, huge)?;
        let flooded = recv_chunk(&mut chunks_rx).await?;
        assert!(flooded.encode_utf16().count() <= 256 * 1024 + 1);
        assert!(flooded.starts_with("\n\n\u{e9}"));
        assert!(flooded.ends_with("\u{e9}\nend.\n"));

        stop_tx.send_replace(true);
        assert!(task.await.is_ok());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn reads_what_was_written_last_when_the_tool_result_stops_it() -> TestResult {
        let (root, tasks, file) = make_task_file()?;
        std::fs::create_dir_all(&tasks)?;
        std::fs::write(&file, "one\n")?;
        let chunks = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let first_chunk = Arc::new(tokio::sync::Notify::new());
        let (stop_tx, stop_rx) = watch::channel(false);
        let root_string = root.to_string_lossy().into_owned();
        let chunks_for_task = Arc::clone(&chunks);
        let first_chunk_for_task = Arc::clone(&first_chunk);
        let task = tokio::spawn(async move {
            tail_claude_task_output(&root_string, SESSION_ID, TASK_ID, stop_rx, |chunk| {
                let chunks = Arc::clone(&chunks_for_task);
                let first_chunk = Arc::clone(&first_chunk_for_task);
                async move {
                    let mut guard = match chunks.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    guard.push(chunk);
                    drop(guard);
                    first_chunk.notify_one();
                }
            })
            .await;
        });
        // Wait for the first chunk to be recorded.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let recorded = {
                    let guard = match chunks.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    guard.clone()
                };
                if recorded == vec!["one\n".to_owned()] {
                    break;
                }
                first_chunk.notified().await;
            }
        })
        .await?;
        std::fs::write(&file, "one\ntwo\n")?;
        stop_tx.send_replace(true);
        assert!(task.await.is_ok());
        let final_chunks = {
            let guard = match chunks.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.clone()
        };
        assert_eq!(final_chunks, vec!["one\n".to_owned(), "two\n".to_owned()]);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn decoder_drops_a_leading_bom_split_across_chunks_and_on_reset() {
        let mut decoder = TextDecoder::new();
        assert_eq!(decoder.decode_stream(&[0xef]), "");
        assert_eq!(decoder.decode_stream(&[0xbb]), "");
        assert_eq!(decoder.decode_stream(&[0xbf]), "");
        assert_eq!(decoder.decode_stream(b"hi"), "hi");
        assert_eq!(decoder.decode_stream(&[0xef, 0xbb, 0xbf]), "\u{feff}");
        assert_eq!(decoder.decode_final(), "");

        let mut whole = TextDecoder::new();
        assert_eq!(whole.decode_stream(&[0xef, 0xbb, 0xbf, b'o', b'k']), "ok");

        // Reset (a new decoder) strips a leading BOM again.
        let mut reset = TextDecoder::new();
        assert_eq!(reset.decode_stream(&[0xef, 0xbb]), "");
        assert_eq!(reset.decode_stream(&[0xbf, b'x']), "x");

        // Once the stream started with other bytes, a later BOM is preserved.
        let mut plain = TextDecoder::new();
        assert_eq!(plain.decode_stream(b"a"), "a");
        assert_eq!(plain.decode_stream(&[0xef, 0xbb, 0xbf]), "\u{feff}");
    }

    fn env(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn uses_the_temp_dir_claude_code_resolves_from_its_environment_on_each_platform() {
        let user = "claude-501";
        let root = |environment: HashMap<String, String>, platform: &str, cwd: Option<&str>| {
            claude_task_output_root(Some(&environment), cwd, platform, Some(501))
        };
        assert_eq!(
            root(env(&[("TMPDIR", "/var/folders/x/T/")]), "linux", None),
            Some(format!("/var/folders/x/T/{user}"))
        );
        assert_eq!(
            root(env(&[("TMP", "/tmp/user/1000")]), "linux", None),
            Some(format!("/tmp/user/1000/{user}"))
        );
        assert_eq!(root(env(&[]), "linux", None), Some(format!("/tmp/{user}")));
        assert_eq!(
            root(env(&[("TMPDIR", "/var/folders/x/T/")]), "darwin", None),
            Some(format!("/tmp/{user}"))
        );
        assert_eq!(
            root(
                env(&[
                    ("CLAUDE_CODE_TMPDIR", "/srv/claude"),
                    ("TMPDIR", "/var/folders/x/T/")
                ]),
                "linux",
                None
            ),
            Some(format!("/srv/claude/{user}"))
        );
        assert_eq!(
            root(
                env(&[
                    ("CLAUDE_CODE_TMPDIR", "/srv/claude"),
                    ("TMPDIR", "/var/folders/x/T/")
                ]),
                "darwin",
                None
            ),
            Some(format!("/srv/claude/{user}"))
        );
        assert_eq!(
            root(env(&[("TMPDIR", "tmp")]), "linux", Some("/work/project")),
            Some(format!("/work/project/tmp/{user}"))
        );
        assert_eq!(
            root(
                env(&[("CLAUDE_CODE_TMPDIR", "../claude")]),
                "darwin",
                Some("/work/project")
            ),
            Some(format!("/work/claude/{user}"))
        );
        assert_eq!(
            claude_task_output_root(Some(&env(&[])), None, "linux", None),
            None
        );
    }
}
