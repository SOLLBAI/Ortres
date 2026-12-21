#![allow(dead_code)]
//! Port of apps/server/src/orchestration-v2/workflowAgentTranscript.ts (87 lines)
//!
//! Declarations: `TRANSCRIPT_READ_BYTE_CAP`, `AGENT_ID_PATTERN`, `decodeJsonLine`,
//! `WorkflowAgentTranscriptCursor`, `initialWorkflowAgentTranscriptCursor`,
//! `WorkflowAgentTranscriptReadObserver`, `parseWorkflowAgentTranscriptLines`,
//! `readWorkflowAgentTranscript`.
//!
//! Workflow members appear only in transcripts, not provider events.
//! Depends on the `workflowFileRead` port (#2040), which supplies
//! `read_contained_workflow_file` and the `WorkflowFileError` type (the Rust
//! counterpart of `OrchestrationWorkflowFileError` from `@ortres/contracts`).

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

use crate::workflow_file_read::{
    WorkflowFileError, WorkflowFileErrorReason, WorkflowFileIdentity, WorkflowFileReadInput,
    WorkflowFileReadOffset, read_contained_workflow_file,
};

const TRANSCRIPT_READ_BYTE_CAP: usize = 512 * 1024;

/// `AGENT_ID_PATTERN = /^[A-Za-z0-9_-]{1,128}$/`, checked without a regex engine.
fn is_valid_agent_id(agent_id: &str) -> bool {
    !agent_id.is_empty()
        && agent_id.len() <= 128
        && agent_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `decodeJsonLine = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))`.
fn decode_json_line(line: &str) -> Option<Value> {
    serde_json::from_str(line).ok()
}

/// `field` from `unknownField.ts`: property access on objects, `None` otherwise.
fn field<'a>(source: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    source
        .and_then(Value::as_object)
        .and_then(|object| object.get(key))
}

fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// `text` from `unknownField.ts`: a trimmed non-empty string, else `None`.
fn text(value: Option<&Value>) -> Option<String> {
    let Value::String(value) = value? else {
        return None;
    };
    let trimmed = value.trim_matches(is_js_space);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// `WorkflowAgentTranscriptCursor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowAgentTranscriptCursor {
    pub offset: u64,
    pub identity: Option<WorkflowFileIdentity>,
}

/// `initialWorkflowAgentTranscriptCursor`.
pub const INITIAL_WORKFLOW_AGENT_TRANSCRIPT_CURSOR: WorkflowAgentTranscriptCursor =
    WorkflowAgentTranscriptCursor {
        offset: 0,
        identity: None,
    };

/// The payload handed to `WorkflowAgentTranscriptReadObserver` after each read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowAgentTranscriptRead {
    pub agent_id: String,
    pub start_offset: u64,
    pub end_offset: u64,
    pub line_count: usize,
}

/// `WorkflowAgentTranscriptReadObserver`: an async observer of transcript reads.
/// The TS `Context.Reference` default is a no-op (`() => Effect.void`); in Rust the
/// observer is installed with [`with_workflow_agent_transcript_read_observer`] and
/// absent means no observation happens.
pub type WorkflowAgentTranscriptReadObserver = Arc<
    dyn Fn(WorkflowAgentTranscriptRead) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync,
>;

tokio::task_local! {
    static WORKFLOW_AGENT_TRANSCRIPT_READ_OBSERVER: WorkflowAgentTranscriptReadObserver;
}

/// Installs `observer` for the duration of `future`, mirroring providing the
/// `WorkflowAgentTranscriptReadObserver` reference in the Effect context.
pub async fn with_workflow_agent_transcript_read_observer<F: Future>(
    observer: WorkflowAgentTranscriptReadObserver,
    future: F,
) -> F::Output {
    WORKFLOW_AGENT_TRANSCRIPT_READ_OBSERVER
        .scope(observer, future)
        .await
}

async fn observe_workflow_agent_transcript_read(read: WorkflowAgentTranscriptRead) {
    let observer = WORKFLOW_AGENT_TRANSCRIPT_READ_OBSERVER
        .try_with(Clone::clone)
        .ok();
    if let Some(observer) = observer {
        observer(read).await;
    }
}

/// Skip harness bookkeeping (attachment and isMeta user lines) and lines without uuids needed for idempotent projection.
fn parse_workflow_agent_transcript_lines(contents: &str) -> Vec<Value> {
    contents
        .split('\n')
        .filter_map(|line| {
            if line.trim_matches(is_js_space).is_empty() {
                return None;
            }
            let entry = decode_json_line(line);
            let entry_type = text(field(entry.as_ref(), "type"));
            if entry_type.as_deref() != Some("assistant") && entry_type.as_deref() != Some("user") {
                return None;
            }
            if field(entry.as_ref(), "isMeta") == Some(&Value::Bool(true))
                || text(field(entry.as_ref(), "uuid")).is_none()
            {
                return None;
            }
            entry
        })
        .collect()
}

/// Input to `readWorkflowAgentTranscript`.
#[derive(Debug, Clone)]
pub struct WorkflowAgentTranscriptReadInput {
    pub transcript_dir: String,
    pub agent_id: String,
    pub cursor: WorkflowAgentTranscriptCursor,
    pub config_dir: Option<String>,
}

/// Result of `readWorkflowAgentTranscript`.
#[derive(Debug, Clone)]
pub struct WorkflowAgentTranscriptReadResult {
    pub lines: Vec<Value>,
    pub cursor: WorkflowAgentTranscriptCursor,
    pub truncated: bool,
}

/// Reads the complete lines written since `cursor`, and the cursor after them.
///
/// `home` is the `HostProcess.HomeDirectory` the TS version obtains inside
/// `readContainedWorkflowFile`; the existing Rust port takes it explicitly.
pub async fn read_workflow_agent_transcript(
    input: WorkflowAgentTranscriptReadInput,
    home: &str,
) -> Result<WorkflowAgentTranscriptReadResult, WorkflowFileError> {
    if !is_valid_agent_id(&input.agent_id) {
        return Err(WorkflowFileError {
            reason: WorkflowFileErrorReason::InvalidPath,
            path: input.agent_id,
            cause: None,
        });
    }
    let path = PathBuf::from(&input.transcript_dir)
        .join(format!("agent-{}.jsonl", input.agent_id))
        .to_string_lossy()
        .into_owned();
    let file = read_contained_workflow_file(
        WorkflowFileReadInput {
            path,
            extension: ".jsonl".to_string(),
            byte_cap: TRANSCRIPT_READ_BYTE_CAP,
            tail: false,
            config_dir: input.config_dir,
            from_offset: Some(WorkflowFileReadOffset {
                offset: input.cursor.offset,
                identity: input.cursor.identity,
            }),
        },
        home,
    )
    .await?;
    let lines = parse_workflow_agent_transcript_lines(&file.contents);
    observe_workflow_agent_transcript_read(WorkflowAgentTranscriptRead {
        agent_id: input.agent_id,
        start_offset: file.start_offset,
        end_offset: file.end_offset,
        line_count: lines.len(),
    })
    .await;
    Ok(WorkflowAgentTranscriptReadResult {
        lines,
        cursor: WorkflowAgentTranscriptCursor {
            offset: file.end_offset,
            identity: Some(file.identity),
        },
        truncated: file.truncated,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::Value;

    use super::{
        INITIAL_WORKFLOW_AGENT_TRANSCRIPT_CURSOR, WorkflowAgentTranscriptCursor,
        WorkflowAgentTranscriptRead, WorkflowFileErrorReason,
        parse_workflow_agent_transcript_lines, read_workflow_agent_transcript,
        with_workflow_agent_transcript_read_observer,
    };
    fn line(value: &Value) -> String {
        format!("{}\n", serde_json::to_string(value).unwrap())
    }

    fn assistant(uuid: &str, text: &str) -> String {
        line(&serde_json::json!({
            "type": "assistant",
            "uuid": uuid,
            "message": {
                "role": "assistant",
                "id": uuid,
                "content": [{ "type": "text", "text": text }],
            },
        }))
    }

    fn uuids(lines: &[Value]) -> Vec<String> {
        lines
            .iter()
            .map(|entry| entry["uuid"].as_str().unwrap().to_string())
            .collect()
    }

    // Port of the single TS case "reads complete lines from its cursor and starts over on a new file".
    #[tokio::test]
    async fn reads_complete_lines_from_its_cursor_and_starts_over_on_a_new_file() {
        use tokio::io::AsyncWriteExt;

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let config_dir =
            std::env::temp_dir().join(format!("wf-transcript-{}-{stamp}", std::process::id()));
        let transcript_dir = config_dir.join("projects").join("test");
        tokio::fs::create_dir_all(&transcript_dir).await.unwrap();
        let file = transcript_dir.join("agent-a1.jsonl");
        let config_dir_str = config_dir.to_string_lossy().into_owned();
        let transcript_dir_str = transcript_dir.to_string_lossy().into_owned();

        let read = |cursor: WorkflowAgentTranscriptCursor| {
            let config_dir_str = config_dir_str.clone();
            let transcript_dir_str = transcript_dir_str.clone();
            async move {
                read_workflow_agent_transcript(
                    super::WorkflowAgentTranscriptReadInput {
                        transcript_dir: transcript_dir_str,
                        agent_id: "a1".to_string(),
                        cursor,
                        config_dir: Some(config_dir_str),
                    },
                    "",
                )
                .await
            }
        };

        let bookkeeping = line(&serde_json::json!({
            "type": "attachment",
            "uuid": "att",
            "attachment": { "type": "skill_listing" },
        })) + &line(&serde_json::json!({
            "type": "user",
            "uuid": "meta",
            "isMeta": true,
            "message": { "content": "context" },
        }));
        let second = assistant("b", "second");

        let mut handle = tokio::fs::File::create(&file).await.unwrap();
        handle
            .write_all(format!("{bookkeeping}{}", assistant("a", "first")).as_bytes())
            .await
            .unwrap();
        handle.write_all(&second.as_bytes()[..20]).await.unwrap();
        handle.flush().await.unwrap();
        drop(handle);

        let first = read(INITIAL_WORKFLOW_AGENT_TRANSCRIPT_CURSOR.clone())
            .await
            .unwrap();
        assert_eq!(uuids(&first.lines), ["a"]);
        assert_eq!(
            first.cursor.offset,
            (bookkeeping.len() + assistant("a", "first").len()) as u64,
            "a half-written line is left for the next read"
        );

        let mut handle = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .await
            .unwrap();
        handle.write_all(&second.as_bytes()[20..]).await.unwrap();
        handle.flush().await.unwrap();
        drop(handle);
        let next = read(first.cursor.clone()).await.unwrap();
        assert_eq!(uuids(&next.lines), ["b"]);
        assert_eq!(
            next.cursor.offset,
            tokio::fs::metadata(&file).await.unwrap().len()
        );

        tokio::fs::remove_file(&file).await.unwrap();
        tokio::fs::write(&file, assistant("c", "replaced"))
            .await
            .unwrap();
        let replaced = read(next.cursor.clone()).await.unwrap();
        assert_eq!(uuids(&replaced.lines), ["c"], "a new inode reads from 0");

        tokio::fs::write(&file, assistant("d", "x")).await.unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                tokio::fs::metadata(&file).await.unwrap().ino(),
                replaced.cursor.identity.as_ref().unwrap().ino
            );
        }
        let shrunk = read(replaced.cursor.clone()).await.unwrap();
        assert_eq!(uuids(&shrunk.lines), ["d"], "a shrunk file reads from 0");

        let _ = tokio::fs::remove_dir_all(&config_dir).await;
    }

    #[test]
    fn parse_skips_bookkeeping_and_uuidless_lines() {
        let contents = format!(
            "{}{}\n\nnot json\n{}",
            line(&serde_json::json!({"type": "attachment", "uuid": "att"})),
            line(&serde_json::json!({"type": "user", "uuid": "meta", "isMeta": true})),
            assistant("a", "first"),
        ) + &line(
            &serde_json::json!({"type": "user", "message": { "content": "no uuid" }}),
        ) + &line(&serde_json::json!({"type": "user", "uuid": "  ", "message": {}}))
            + &line(
                &serde_json::json!({"type": "user", "uuid": "u1", "message": { "content": "hi" }}),
            );
        assert_eq!(
            uuids(&parse_workflow_agent_transcript_lines(&contents)),
            ["a", "u1"]
        );
    }

    #[tokio::test]
    async fn invalid_agent_id_is_invalid_path() {
        for agent_id in ["", "../x", "a/b", "a.b", "with space"] {
            let err = read_workflow_agent_transcript(
                super::WorkflowAgentTranscriptReadInput {
                    transcript_dir: "/tmp".to_string(),
                    agent_id: agent_id.to_string(),
                    cursor: INITIAL_WORKFLOW_AGENT_TRANSCRIPT_CURSOR.clone(),
                    config_dir: None,
                },
                "",
            )
            .await
            .unwrap_err();
            assert_eq!(err.reason, WorkflowFileErrorReason::InvalidPath);
            assert_eq!(err.path, agent_id);
        }
    }

    #[tokio::test]
    async fn observer_receives_read_offsets_and_line_count() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let config_dir = std::env::temp_dir().join(format!(
            "wf-transcript-observer-{}-{stamp}",
            std::process::id()
        ));
        let transcript_dir = config_dir.join("projects").join("test");
        tokio::fs::create_dir_all(&transcript_dir).await.unwrap();
        tokio::fs::write(
            transcript_dir.join("agent-a1.jsonl"),
            assistant("a", "first"),
        )
        .await
        .unwrap();

        let seen: Arc<Mutex<Vec<WorkflowAgentTranscriptRead>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let observer: super::WorkflowAgentTranscriptReadObserver = Arc::new(move |read| {
            let seen_clone = Arc::clone(&seen_clone);
            Box::pin(async move {
                seen_clone.lock().unwrap().push(read);
            })
        });
        let result = with_workflow_agent_transcript_read_observer(observer, async {
            read_workflow_agent_transcript(
                super::WorkflowAgentTranscriptReadInput {
                    transcript_dir: transcript_dir.to_string_lossy().into_owned(),
                    agent_id: "a1".to_string(),
                    cursor: INITIAL_WORKFLOW_AGENT_TRANSCRIPT_CURSOR.clone(),
                    config_dir: Some(config_dir.to_string_lossy().into_owned()),
                },
                "",
            )
            .await
        })
        .await
        .unwrap();

        assert_eq!(uuids(&result.lines), ["a"]);
        {
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].agent_id, "a1");
            assert_eq!(seen[0].start_offset, 0);
            assert_eq!(seen[0].end_offset, result.cursor.offset);
            assert_eq!(seen[0].line_count, 1);
        }

        let _ = tokio::fs::remove_dir_all(&config_dir).await;
    }
}
