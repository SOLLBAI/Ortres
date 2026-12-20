#![allow(dead_code)]

//! Port of `packages/provider-acp-registry/src/server/kimiAcp.ts` (134 lines).
//!
//! The TS file is a two-stage Effect closure: `makeKimiPromptOutcomeWatch`
//! yields `watch(sessionId)`, which yields `check(result)`. In Rust the two
//! closures are a struct factory: `make_kimi_prompt_outcome_watch` returns a
//! `KimiPromptOutcomeWatch`, whose `watch` method returns a
//! `KimiPromptOutcomeCheck` (the TS `check` closure), callable with a
//! `stop_reason` string. `EffectAcpSchema.PromptResponse` is not ported and
//! only `stopReason` is read, so the check takes `&str` instead of inventing
//! a contract type. `FileSystem`/`Path` become `std` path/fs calls, the
//! 40x50ms `Schedule.spaced` retry becomes a `tokio::time::sleep` loop, and
//! the TS test's `FileSystem.open` + `TestClock` seams become an injectable
//! poll hook used only by tests.

use serde::Deserialize;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::adapter_event::{OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};

/// `NATIVE_SESSION_ID = /^[\w-]+$/`; JS `\w` is ASCII, so this stays ASCII.
const NATIVE_SESSION_ID: &str = r"^[A-Za-z0-9_-]+$";
/// `READ_CHUNK_BYTES = 65_536`.
const READ_CHUNK_BYTES: usize = 65_536;
/// Retry budget from `Effect.retry({ times: 40, schedule: Schedule.spaced("50 millis") })`.
const RETRY_TIMES: usize = 40;
const RETRY_DELAY: Duration = Duration::from_millis(50);

/// `KimiTurnEnded` wire record (extra fields ignored, as in Schema).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KimiTurnEnded {
    #[serde(rename = "type")]
    pub record_type: String,
    #[serde(rename = "agentId")]
    pub agent_id: String,
    pub reason: String,
    #[serde(default)]
    pub error: Option<KimiTurnEndedError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KimiTurnEndedError {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub retryable: Option<bool>,
}

/// `KimiTurnNotEnded` tagged-error sentinel: retries only while this is raised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KimiTurnNotEnded;

impl std::fmt::Display for KimiTurnNotEnded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KimiTurnNotEnded")
    }
}

impl std::error::Error for KimiTurnNotEnded {}

/// `decodeTurnEnded`: `None` on invalid JSON / wrong literal / missing fields.
pub fn decode_turn_ended(line: &str) -> Option<KimiTurnEnded> {
    let record: KimiTurnEnded = serde_json::from_str(line).ok()?;
    if record.record_type != "turn.ended" || record.agent_id != "main" {
        return None;
    }
    Some(record)
}

/// `noOutcome`: an outcome check that always succeeds with no failure.
fn no_outcome(_stop_reason: &str) -> Option<OrchestrationV2ProviderFailure> {
    None
}

/// `turnFailure(ended)`.
pub fn turn_failure(ended: &KimiTurnEnded) -> Option<OrchestrationV2ProviderFailure> {
    if ended.reason != "failed" {
        return None;
    }
    let code = ended.error.as_ref().and_then(|e| e.code.as_deref());
    let message = ended
        .error
        .as_ref()
        .and_then(|e| e.message.as_deref())
        .unwrap_or("Kimi stopped this turn because of an error.");
    let class = match code {
        Some("provider.rate_limit") => OrchestrationV2ProviderFailureClass::UsageLimit,
        Some("provider.connection_error") => OrchestrationV2ProviderFailureClass::TransportError,
        _ => OrchestrationV2ProviderFailureClass::ProviderError,
    };
    Some(make_provider_failure(&ProviderFailureInput {
        cause: None,
        message: Some(message),
        code,
        class: Some(class),
        retryable: ended.error.as_ref().and_then(|e| e.retryable),
        reset_at: None,
    }))
}

fn is_native_session_id(session_id: &str) -> bool {
    // ASCII `[\w-]` per JS RegExp; avoids a regex dependency for one anchor test.
    !session_id.is_empty()
        && session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The `watch(sessionId)` stage: resolves `before`/`startOffset` once.
pub struct KimiPromptOutcomeWatch {
    sessions_directory: PathBuf,
    session_id: String,
    invalid: bool,
    poll_delay: Duration,
    on_poll: Option<Box<dyn FnMut() + Send>>,
}

/// The `check(result)` stage returned by `watch`.
pub struct KimiPromptOutcomeCheck {
    before: Option<PathBuf>,
    start_offset: u64,
    sessions_directory: PathBuf,
    session_id: String,
    poll_delay: Duration,
    on_poll: Option<Box<dyn FnMut() + Send>>,
}

/// `makeKimiPromptOutcomeWatch(configuredHome)` factory stage.
pub fn make_kimi_prompt_outcome_watch(configured_home: Option<&str>) -> KimiPromptOutcomeWatch {
    let home = configured_home
        .map(str::to_owned)
        .unwrap_or_else(ortres_shared::host_process::home_directory);
    let _ = NATIVE_SESSION_ID; // kept as the canonical pattern text beside the ASCII check
    KimiPromptOutcomeWatch {
        sessions_directory: PathBuf::from(home).join("sessions"),
        session_id: String::new(),
        invalid: false,
        poll_delay: RETRY_DELAY,
        on_poll: None,
    }
}

impl KimiPromptOutcomeWatch {
    /// Test seam replacing the TS `FileSystem.open` finalizer queue: called
    /// once per read poll, after the log for that poll has been read+closed.
    pub fn with_poll_hook(mut self, hook: Box<dyn FnMut() + Send>) -> Self {
        self.on_poll = Some(hook);
        self
    }

    pub fn with_poll_delay(mut self, delay: Duration) -> Self {
        self.poll_delay = delay;
        self
    }

    /// `watch(sessionId)`: invalid session id -> `noOutcome` check.
    pub fn watch(mut self, session_id: &str) -> KimiPromptOutcomeCheck {
        let invalid = !is_native_session_id(session_id);
        self.session_id = session_id.to_owned();
        self.invalid = invalid;
        let before = if invalid { None } else { self.find_wire() };
        let start_offset = before
            .as_ref()
            .map(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
            .unwrap_or(0);
        KimiPromptOutcomeCheck {
            before,
            start_offset,
            sessions_directory: self.sessions_directory.clone(),
            session_id: self.session_id.clone(),
            poll_delay: self.poll_delay,
            on_poll: self.on_poll.take(),
        }
    }

    fn wire_path(&self, workspace: &str) -> PathBuf {
        self.sessions_directory
            .join(workspace)
            .join(&self.session_id)
            .join("agents")
            .join("main")
            .join("wire.jsonl")
    }

    fn find_wire(&self) -> Option<PathBuf> {
        let entries = std::fs::read_dir(&self.sessions_directory).ok()?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let candidate = self.wire_path(name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
        None
    }
}

impl KimiPromptOutcomeCheck {
    /// `check(result)`: `stop_reason` is `result.stopReason` (the only field read).
    pub async fn check(mut self, stop_reason: &str) -> Option<OrchestrationV2ProviderFailure> {
        if stop_reason != "end_turn" {
            return None;
        }
        if self.session_invalid() {
            return no_outcome(stop_reason);
        }
        // `before` is fixed at watch time; a new session's log can first appear with its first prompt.
        let wire = match (&self.before, self.find_wire()) {
            (Some(w), _) => Some(w.clone()),
            (None, found) => found,
        };
        let wire = wire?;

        let mut offset = self.start_offset;
        let mut attempt = 0_usize;
        loop {
            match self.read_appended(&wire, &mut offset) {
                Ok(ended) => return turn_failure(&ended),
                // Kimi writes `turn.ended` on a microtask after it answers the prompt.
                Err(_) if attempt < RETRY_TIMES => {
                    attempt += 1;
                    tokio::time::sleep(self.poll_delay).await;
                }
                Err(_) => {
                    // Catch-all: log warning, no outcome. (No logging dependency in this crate slice.)
                    let _ = "Kimi's session log has no outcome for this turn.";
                    return None;
                }
            }
        }
    }

    fn session_invalid(&self) -> bool {
        !is_native_session_id(&self.session_id)
    }

    fn wire_path(&self, workspace: &str) -> PathBuf {
        self.sessions_directory
            .join(workspace)
            .join(&self.session_id)
            .join("agents")
            .join("main")
            .join("wire.jsonl")
    }

    fn find_wire(&self) -> Option<PathBuf> {
        let entries = std::fs::read_dir(&self.sessions_directory).ok()?;
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let candidate = self.wire_path(&name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
        None
    }

    fn read_appended(
        &mut self,
        wire: &Path,
        offset: &mut u64,
    ) -> Result<KimiTurnEnded, KimiTurnNotEnded> {
        let ended = read_appended_inner(wire, offset);
        if let Some(hook) = self.on_poll.as_mut() {
            hook();
        }
        ended
    }
}

fn read_appended_inner(wire: &Path, offset: &mut u64) -> Result<KimiTurnEnded, KimiTurnNotEnded> {
    let mut file = std::fs::File::open(wire).map_err(|_| KimiTurnNotEnded)?;
    file.seek(SeekFrom::Start(*offset))
        .map_err(|_| KimiTurnNotEnded)?;
    let mut chunks: Vec<u8> = Vec::new();
    let mut buffer = vec![0_u8; READ_CHUNK_BYTES];
    loop {
        let n = file.read(&mut buffer).map_err(|_| KimiTurnNotEnded)?;
        if n == 0 {
            break;
        }
        chunks.extend_from_slice(&buffer[..n]);
    }
    // Each poll decodes only the complete lines appended since the last one.
    let complete = chunks
        .iter()
        .rposition(|b| *b == b'\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    *offset += complete as u64;
    let text = String::from_utf8_lossy(&chunks[..complete]);
    let mut ended: Option<KimiTurnEnded> = None;
    for line in text.split('\n') {
        if !line.contains("\"turn.ended\"") {
            continue;
        }
        if let Some(record) = decode_turn_ended(line) {
            ended = Some(record);
        }
    }
    ended.ok_or(KimiTurnNotEnded)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SESSION_ID: &str = "session_06abd65a-ab8c-4f7a-a504-9b105fc7cd0d";

    fn failed_turn(turn_id: u32) -> String {
        format!(
            "{{\"type\":\"turn.ended\",\"agentId\":\"main\",\"turnId\":{turn_id},\"reason\":\"failed\",\"error\":{{\"code\":\"provider.overloaded\",\"message\":\"upstream overloaded\",\"name\":\"APIProviderOverloadedError\",\"details\":{{\"statusCode\":500}},\"retryable\":true}},\"durationMs\":138873,\"time\":1794813146537}}\n"
        )
    }

    fn completed_turn(turn_id: u32) -> String {
        format!(
            "{{\"type\":\"turn.ended\",\"agentId\":\"main\",\"turnId\":{turn_id},\"reason\":\"completed\"}}\n"
        )
    }

    fn append(path: &Path, text: &str) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .expect("open append");
        f.write_all(text.as_bytes()).expect("append");
    }

    /// TS case (only one): "fails only the turn this prompt ended, once Kimi
    /// writes its outcome". Poll hook replaces the TS `open`-finalizer Queue
    /// signal; real 5ms sleeps replace `TestClock.adjust("50 millis")`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fails_only_the_turn_this_prompt_ended_once_kimi_writes_its_outcome() {
        let home = tempfile::tempdir().expect("tempdir");
        let agent_dir = home
            .path()
            .join("sessions")
            .join("wd_proj_1")
            .join(SESSION_ID)
            .join("agents")
            .join("main");
        std::fs::create_dir_all(&agent_dir).expect("agent dir");
        let wire = agent_dir.join("wire.jsonl");
        // An earlier turn's failure is history, not this prompt's outcome.
        std::fs::write(&wire, failed_turn(0)).expect("seed wire");

        let polls = Arc::new(AtomicUsize::new(0));
        let polls_hook = polls.clone();
        let make_watch = |polls: Arc<AtomicUsize>| {
            make_kimi_prompt_outcome_watch(Some(home.path().to_str().expect("home str")))
                .with_poll_delay(Duration::from_millis(5))
                .with_poll_hook(Box::new(move || {
                    polls.fetch_add(1, Ordering::SeqCst);
                }))
                .watch(SESSION_ID)
        };

        // completed turn -> undefined (no failure)
        let watch1 = make_watch(polls_hook.clone());
        // Re-resolve before-offset now, mirroring TS watch() captured before append.
        let check1 = watch1;
        append(&wire, &completed_turn(1));
        assert!(check1.check("end_turn").await.is_none());
        let _ = polls.load(Ordering::SeqCst);

        // failed turn: partial write, fork check, signal, append remainder.
        let failed_text = failed_turn(2);
        let watch2 = make_watch(polls_hook.clone());
        let check2 = watch2;
        append(&wire, &failed_text[..40]);
        let before_polls = polls.load(Ordering::SeqCst);
        let task = tokio::spawn(async move { check2.check("end_turn").await });
        // Wait for first poll to close (the TS Queue.take(polls)).
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while polls.load(Ordering::SeqCst) <= before_polls {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for first poll"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        append(&wire, &failed_text[40..]);
        let failure = task.await.expect("check task").expect("failure present");
        assert_eq!(
            failure.class,
            OrchestrationV2ProviderFailureClass::ProviderError
        );
        assert_eq!(failure.message, "upstream overloaded");
        assert_eq!(failure.code.as_deref(), Some("provider.overloaded"));
        assert_eq!(failure.retryable, Some(true));
    }

    #[test]
    fn decode_turn_ended_rejects_wrong_literals() {
        assert!(decode_turn_ended("not json").is_none());
        assert!(
            decode_turn_ended(r#"{"type":"turn.started","agentId":"main","reason":"completed"}"#)
                .is_none()
        );
        assert!(
            decode_turn_ended(r#"{"type":"turn.ended","agentId":"other","reason":"completed"}"#)
                .is_none()
        );
        let ended = decode_turn_ended(&completed_turn(9)).expect("valid");
        assert_eq!(ended.reason, "completed");
        assert!(turn_failure(&ended).is_none());
    }

    #[test]
    fn session_id_regex_is_ascii() {
        assert!(is_native_session_id(SESSION_ID));
        assert!(!is_native_session_id(""));
        assert!(!is_native_session_id("séssion"));
        assert!(!is_native_session_id("a/b"));
    }

    #[test]
    fn turn_failure_maps_classes_and_defaults() {
        let rate = decode_turn_ended(r#"{"type":"turn.ended","agentId":"main","reason":"failed","error":{"code":"provider.rate_limit"}}"#).expect("rate");
        let f = turn_failure(&rate).expect("failure");
        assert_eq!(f.class, OrchestrationV2ProviderFailureClass::UsageLimit);
        assert_eq!(f.message, "Kimi stopped this turn because of an error.");
        let conn = decode_turn_ended(r#"{"type":"turn.ended","agentId":"main","reason":"failed","error":{"code":"provider.connection_error","message":"boom","retryable":false}}"#).expect("conn");
        let f = turn_failure(&conn).expect("failure");
        assert_eq!(f.class, OrchestrationV2ProviderFailureClass::TransportError);
        assert_eq!(f.retryable, Some(false));
    }

    #[test]
    fn invalid_session_check_is_no_outcome() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let check =
            make_kimi_prompt_outcome_watch(Some("/nonexistent-kimi-home-2079")).watch("../escape");
        let out = rt.block_on(check.check("end_turn"));
        assert!(out.is_none());
    }
}
