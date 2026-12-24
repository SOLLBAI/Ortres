//! `apps/server/src/provider/acp/AntigravityTurnOutcome.test.ts`. Every log is written in a
//! temporary folder.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use rusqlite::params;
use serde_json::json;

use super::*;

const USER_INPUT: i64 = 14;
const PLANNER_RESPONSE: i64 = 15;
const TOOL: i64 = 8;
const ERROR_MESSAGE: i64 = 17;

const OWN: &str = "e6aba774-5472-4277-b6ee-27b2e05570a7";

/// Error-step payloads trimmed from Antigravity 1.4.5 against a local Gemini endpoint.
fn error_payload(error: &str) -> Vec<u8> {
    let text = format!(
        "Agent execution terminated due to error.\u{12}agent executor error: {error}: {error}\n(1) attached stack trace\n  -- stack trace:"
    );
    [&[0x0a, 0x24], text.as_bytes()].concat()
}

/// An unparsable reset timestamp must not hide the reset delay, nor a retry delay outrank it.
fn quota_error() -> Vec<u8> {
    error_payload(
        "Error 429, Message: Quota exhausted for test model., Status: RESOURCE_EXHAUSTED, Details: [map[@type:type.googleapis.com/google.rpc.RetryInfo retryDelay:42s] map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:googleapis.com metadata:map[quotaResetDelay:3600s quotaResetTimeStamp:soon] reason:QUOTA_EXHAUSTED]]",
    )
}

fn rate_limit_error() -> Vec<u8> {
    error_payload(
        "Error 429, Message: Resource has been exhausted (e.g. check quota)., Status: RESOURCE_EXHAUSTED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:cloudcode-pa.googleapis.com reason:RATE_LIMIT_EXCEEDED] map[@type:type.googleapis.com/google.rpc.RetryInfo retryDelay:42s]]",
    )
}

/// Antigravity 1.5 with a Google account writes "STATUS (code NNN): message".
fn status_not_found_error() -> Vec<u8> {
    let text = "NOT_FOUND (code 404): Requested entity was not found.\u{1a}\u{80}\u{1}HTTP 404 Not Found\n\n{\"error\":{\"code\":404,\"message\":\"Requested entity was not found.\",\"status\":\"NOT_FOUND\"}}";
    [&[0x12, 0x37], text.as_bytes()].concat()
}

fn status_quota_error() -> Vec<u8> {
    let text = "RESOURCE_EXHAUSTED (code 429): Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 4m42s.";
    [&[0x12, 0x6e], text.as_bytes()].concat()
}

struct Profile {
    directory: tempfile::TempDir,
    conversations: PathBuf,
}

impl Profile {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let conversations = directory
            .path()
            .join("antigravity-acp")
            .join("conversations");
        std::fs::create_dir_all(&conversations).unwrap();
        Self {
            directory,
            conversations,
        }
    }

    fn database(&self, session_id: &str) -> PathBuf {
        self.conversations.join(format!("{session_id}.db"))
    }

    fn append(&self, session_id: &str, steps: &[(i64, Vec<u8>)]) {
        let database = Connection::open(self.database(session_id)).unwrap();
        database
            .execute(
                "CREATE TABLE IF NOT EXISTS steps (idx INTEGER PRIMARY KEY, step_type INTEGER, step_payload BLOB)",
                [],
            )
            .unwrap();
        for (step_type, payload) in steps {
            database
                .execute(
                    "INSERT INTO steps (step_type, step_payload) VALUES (?, ?)",
                    params![step_type, payload],
                )
                .unwrap();
        }
    }

    /// The check, with the clock at the epoch as Effect's `TestClock` has it.
    async fn watch(&self, session_id: &str) -> PromptOutcomeCheck {
        let directory = self.directory.path().to_string_lossy().into_owned();
        watch_at(directory, session_id.to_owned(), Arc::new(|| 0)).await
    }

    async fn turn(
        &self,
        steps: &[(i64, Vec<u8>)],
        stop_reason: &str,
        retired: bool,
    ) -> Option<Value> {
        let check = self.watch(OWN).await;
        self.append(OWN, steps);
        outcome(&check, stop_reason, retired).await
    }

    /// One `end_turn` whose last step is `error`.
    async fn failed(&self, error: Vec<u8>) -> Value {
        let steps = [(USER_INPUT, input()), (ERROR_MESSAGE, error)];
        self.turn(&steps, "end_turn", false).await.unwrap()
    }
}

async fn outcome(check: &PromptOutcomeCheck, stop_reason: &str, retired: bool) -> Option<Value> {
    let result = json!({ "stopReason": stop_reason });
    check(result, retired).await.map(|outcome| {
        let mut value = json!({
            "failure": outcome.failure,
            "threadDisposition": outcome.thread_disposition,
        });
        if let Some(resume_with) = outcome.resume_with {
            value["resumeWith"] = json!(resume_with);
        }
        value
    })
}

fn input() -> Vec<u8> {
    b"Run the fixture.".to_vec()
}

fn reply() -> Vec<u8> {
    b"FIXTURE_OK".to_vec()
}

fn reusable(failure: Value) -> Value {
    json!({ "failure": failure, "threadDisposition": "reusable" })
}

fn typed_refusal() -> Value {
    reusable(json!({
        "class": "usage_limit",
        "message": "You have reached your Antigravity quota for this period.",
        "code": "QUOTA_EXHAUSTED",
        "retryable": true,
    }))
}

// AntigravityTurnOutcome.test.ts "fails only turns whose own steps end in an upstream error"
#[tokio::test]
async fn fails_only_turns_whose_own_steps_end_in_an_upstream_error() {
    let profile = Profile::new();
    let answered = [(USER_INPUT, input()), (PLANNER_RESPONSE, reply())];

    // The first prompt creates the session log.
    assert_eq!(profile.turn(&answered, "end_turn", false).await, None);
    assert_eq!(
        profile.failed(quota_error()).await,
        reusable(json!({
            "class": "usage_limit",
            "message": "You have reached your Antigravity quota for this period.",
            "code": "RESOURCE_EXHAUSTED",
            "retryable": true,
            "resetAt": "1970-01-01T01:00:00.000Z",
        }))
    );
    let quota = profile.failed(status_quota_error()).await;
    assert_eq!(quota["failure"]["class"], "usage_limit");
    assert_eq!(quota["failure"]["resetAt"], "1970-01-01T00:04:42.000Z");
    // The earlier error step is outside this turn.
    let quoted = b"Usage Limit Reached\n\nYou have reached your current quota for this period. Your limit will reset in 1 hour.".to_vec();
    let steps = [(USER_INPUT, input()), (PLANNER_RESPONSE, quoted)];
    assert_eq!(profile.turn(&steps, "end_turn", false).await, None);
    assert_eq!(
        profile.failed(rate_limit_error()).await,
        reusable(json!({
            "class": "usage_limit",
            "message": "Resource has been exhausted (e.g. check quota).",
            "code": "RESOURCE_EXHAUSTED",
            "retryable": true,
            "resetAt": "1970-01-01T00:00:42.000Z",
        }))
    );
    let invalid = error_payload(
        "Error 400, Message: Request contains an invalid argument., Status: INVALID_ARGUMENT, Details: []",
    );
    assert_eq!(
        profile.failed(invalid).await,
        reusable(json!({
            "class": "provider_error",
            "message": "Request contains an invalid argument.",
            "code": "INVALID_ARGUMENT",
            "retryable": false,
        }))
    );
    let mut bad_gateway = error_payload(
        "Error 502, Message: Bad Gateway: Failed to connect to backend API, Status: 502 Bad Gateway, Details: []",
    );
    bad_gateway.extend_from_slice(b"\nThe model is currently unreachable.");
    let bad_gateway = profile.failed(bad_gateway).await;
    assert_eq!(bad_gateway["failure"]["class"], "provider_error");
    assert_eq!(
        bad_gateway["failure"]["message"],
        "Bad Gateway: Failed to connect to backend API"
    );
    assert_eq!(bad_gateway["failure"]["retryable"], true);
    // A prompt the watchdog retired keeps an absolute reset time but drops a relative one.
    let steps = [(USER_INPUT, input()), (ERROR_MESSAGE, rate_limit_error())];
    let retired = profile.turn(&steps, "end_turn", true).await.unwrap();
    assert_eq!(retired["failure"].get("resetAt"), None);
    let absolute = error_payload(
        "Error 429, Message: Quota exhausted for test model., Status: RESOURCE_EXHAUSTED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:googleapis.com metadata:map[quotaResetDelay:3600s quotaResetTimeStamp:2026-11-09T01:05:00Z] reason:QUOTA_EXHAUSTED]]",
    );
    let steps = [(USER_INPUT, input()), (ERROR_MESSAGE, absolute)];
    let retired = profile.turn(&steps, "end_turn", true).await.unwrap();
    assert_eq!(retired["failure"]["resetAt"], "2026-11-09T01:05:00.000Z");
    // A 404 after the turn already reached the model is a transient edge error, not a bad
    // model.
    let not_found = error_payload(
        "Error 404, Message: Requested entity was not found., Status: NOT_FOUND, Details: []",
    );
    for error in [not_found, status_not_found_error()] {
        let steps = [
            (USER_INPUT, input()),
            (PLANNER_RESPONSE, reply()),
            (TOOL, reply()),
            (ERROR_MESSAGE, error),
        ];
        let mut expected = reusable(json!({
            "class": "provider_error",
            "message": "Requested entity was not found.",
            "code": "NOT_FOUND",
            "retryable": true,
        }));
        expected["resumeWith"] = json!("continue");
        assert_eq!(
            profile.turn(&steps, "end_turn", false).await,
            Some(expected)
        );
    }
    // A 404 before the model answered is an unknown or unentitled model.
    let unknown = profile.failed(status_not_found_error()).await;
    assert_eq!(unknown["failure"]["retryable"], false);
    // A saved thinking block without a valid signature fails every later prompt.
    for message in [
        "messages.1.content.0.thinking.signature: Field required",
        "messages.3.content.0: Invalid `signature` in `thinking` block",
    ] {
        let error = error_payload(&format!(
            "Error 400, Message: {{\"type\":\"error\",\"error\":{{\"type\":\"invalid_request_error\",\"message\":\"{message}\"}}}}, Status: INVALID_ARGUMENT, Details: []"
        ));
        let broken = profile.failed(error).await;
        assert_eq!(broken["failure"]["code"], "INVALID_THINKING_SIGNATURE");
        assert_eq!(broken["threadDisposition"], "broken");
    }
    // A completed tool keeps its usage, and the turn still fails.
    let steps = [
        (USER_INPUT, input()),
        (PLANNER_RESPONSE, reply()),
        (TOOL, reply()),
        (ERROR_MESSAGE, quota_error()),
    ];
    let after_tool = profile.turn(&steps, "end_turn", false).await.unwrap();
    assert_eq!(after_tool["failure"]["class"], "usage_limit");
    assert_eq!(profile.turn(&answered, "end_turn", false).await, None);
    // The agent maps the SDK's QUOTA_EXHAUSTED stop reason to `refusal`.
    assert_eq!(
        profile.turn(&[], "refusal", false).await,
        Some(typed_refusal())
    );
}

#[cfg(unix)]
fn link_file(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

// AntigravityTurnOutcome.test.ts "reads only this session's own unlinked log"
#[cfg(unix)]
#[tokio::test]
async fn never_reads_a_linked_log() {
    let profile = Profile::new();
    let peer = "0d9c2b4e-1111-4222-8333-944455556666";
    // own.db links to a peer session; the peer's new error step is not this turn's.
    profile.append(peer, &[(USER_INPUT, b"peer".to_vec())]);
    link_file(&profile.database(peer), &profile.database(OWN));
    let linked = profile.watch(OWN).await;
    profile.append(peer, &[(ERROR_MESSAGE, quota_error())]);
    assert_eq!(outcome(&linked, "end_turn", false).await, None);
    let refused = outcome(&linked, "refusal", false).await.unwrap();
    assert_eq!(refused["failure"]["class"], "usage_limit");
}

// AntigravityTurnOutcome.test.ts "reads only this session's own unlinked log" (second half)
#[tokio::test]
async fn keeps_a_typed_refusal_when_the_log_is_unreadable() {
    let profile = Profile::new();
    std::fs::write(profile.database(OWN), "not a database").unwrap();
    let corrupt = profile.watch(OWN).await;
    assert_eq!(outcome(&corrupt, "end_turn", false).await, None);
    assert_eq!(
        outcome(&corrupt, "refusal", false).await,
        Some(typed_refusal())
    );
}

// Lines 253–262 of the source; the TypeScript suite has no case for a replaced log.
#[tokio::test]
async fn ignores_a_log_that_replaced_the_one_watched() {
    let profile = Profile::new();
    let other = "0d9c2b4e-1111-4222-8333-944455556666";
    profile.append(OWN, &[(USER_INPUT, input())]);
    profile.append(
        other,
        &[(USER_INPUT, input()), (ERROR_MESSAGE, quota_error())],
    );
    let check = profile.watch(OWN).await;
    std::fs::rename(profile.database(other), profile.database(OWN)).unwrap();
    assert_eq!(outcome(&check, "end_turn", false).await, None);
}
