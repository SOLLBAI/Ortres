#![allow(dead_code)]

//! Port of `packages/source-control-tanstack-source/src/server/tanStackSourceEvents.ts`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::stream::{self, BoxStream};
use reqwest::Method;

use super::server_tan_stack_source_credentials::TanStackSourceCredentials;
use super::server_tan_stack_source_hosts::{
    tan_stack_source_host, tan_stack_source_repository_path,
};
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpRequest};

/// Source sends `: ok` every 15 seconds and ends each stream after 60.
const SILENCE_LIMIT: Duration = Duration::from_secs(45);
/// A stream that stayed open this long was healthy however it ended; Source closes at 60s.
const HEALTHY_AFTER: Duration = Duration::from_secs(30);
const MAX_FAILURES: u32 = 6;
const MAX_BACKOFF_MS: u64 = 60_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestEventsInput {
    pub host: String,
    pub repository: String,
    pub number: u64,
}

/// Reads Source's stream a line at a time; true where a frame that reports a change ends. Source
/// also sends frames with an id alone, which only move the cursor, and `: ok` keep-alives; a
/// generic SSE decoder drops the former without recording their id.
#[derive(Debug, Default)]
pub struct FrameReader {
    pub last_event_id: Option<String>,
    reports: bool,
}

impl FrameReader {
    /// `frameReader`'s returned function.
    pub fn read(&mut self, line: &str) -> bool {
        if line.is_empty() {
            return std::mem::take(&mut self.reports);
        }
        if line.starts_with(':') {
            return false;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "id" => self.last_event_id = Some(value.to_string()),
            "event" | "data" => self.reports = true,
            _ => {}
        }
        false
    }
}

/// `Stream.decodeText` then `Stream.splitLines`: a line ends at `\r`, `\n` or `\r\n`.
#[derive(Debug, Default)]
struct Lines {
    held: Vec<u8>,
    after_cr: bool,
    past_first: bool,
}

impl Lines {
    fn take(&mut self) -> String {
        let bytes = std::mem::take(&mut self.held);
        let line = String::from_utf8_lossy(&bytes);
        let first = !std::mem::replace(&mut self.past_first, true);
        match line.strip_prefix('\u{feff}') {
            Some(rest) if first => rest.to_string(),
            _ => line.into_owned(),
        }
    }

    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for &byte in chunk {
            let after_cr = std::mem::replace(&mut self.after_cr, byte == b'\r');
            match byte {
                b'\n' if after_cr => {}
                b'\r' | b'\n' => lines.push(self.take()),
                _ => self.held.push(byte),
            }
        }
        lines
    }

    fn finish(&mut self) -> Option<String> {
        (!self.held.is_empty()).then(|| self.take())
    }
}

/// How one connection ended: Source closes every stream after a minute, which is `reconnect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    Reconnect { healthy: bool },
    Stop,
}

struct Open {
    body: BoxStream<'static, Result<Vec<u8>, String>>,
    opened_at: Instant,
    events: u64,
    lines: Lines,
}

enum Phase {
    Connect,
    Read(Box<Open>),
    Ended(Ending),
}

struct Follow {
    http_client: HttpClient,
    credentials: Arc<TanStackSourceCredentials>,
    target: PullRequestEventsInput,
    reader: FrameReader,
    failures: u32,
    pending: VecDeque<()>,
    phase: Phase,
}

const FAILED: Ending = Ending::Reconnect { healthy: false };

impl Follow {
    async fn connect(&mut self) -> Phase {
        let credential = match self.credentials.get(&self.target.host).await {
            Ok(credential) => credential,
            Err(cause) => {
                tracing::debug!(%cause, "TanStack Source event stream failed");
                return Phase::Ended(FAILED);
            }
        };
        let mut headers = vec![
            ("accept".to_string(), "text/event-stream".to_string()),
            ("user-agent".to_string(), "t3code".to_string()),
            (
                "authorization".to_string(),
                format!("Bearer {}", credential.token.value()),
            ),
        ];
        if let Some(id) = &self.reader.last_event_id {
            headers.push(("last-event-id".to_string(), id.clone()));
        }
        let request = HttpRequest {
            method: Method::GET,
            url: format!(
                "https://{}/api/v1/repos/{}/events?scope=pr&number={}",
                self.target.host, self.target.repository, self.target.number
            ),
            headers,
            body: None,
        };
        let response = match (self.http_client)(request).await {
            Ok(response) => response,
            Err(cause) => {
                tracing::debug!(%cause, "TanStack Source event stream failed");
                return Phase::Ended(FAILED);
            }
        };
        if matches!(response.status, 401 | 403 | 404) {
            return Phase::Ended(Ending::Stop);
        }
        if response.status != 200 {
            return Phase::Ended(FAILED);
        }
        // A stream with nothing to resume from is a catch-up point; one sent `Last-Event-ID`
        // resumes where the last left off, so it misses nothing and needs no refresh of its own.
        if self.reader.last_event_id.is_none() {
            self.pending.push_back(());
        }
        // Each connection reads its frames from the start.
        self.reader.reports = false;
        Phase::Read(Box::new(Open {
            body: response.body,
            opened_at: Instant::now(),
            events: 0,
            lines: Lines::default(),
        }))
    }

    async fn read(&mut self, mut open: Box<Open>) -> Phase {
        let chunk = tokio::time::timeout(SILENCE_LIMIT, open.body.next()).await;
        let lines = match chunk {
            Ok(Some(Ok(chunk))) => open.lines.push(&chunk),
            Ok(None) => {
                if let Some(line) = open.lines.finish()
                    && self.reader.read(&line)
                {
                    open.events += 1;
                    self.pending.push_back(());
                }
                // An event, or a stream that ran most of its minute, proves it worked.
                let healthy = open.events > 0 || open.opened_at.elapsed() >= HEALTHY_AFTER;
                return Phase::Ended(Ending::Reconnect { healthy });
            }
            Ok(Some(Err(cause))) => {
                tracing::debug!(%cause, "TanStack Source event stream failed");
                return Phase::Ended(FAILED);
            }
            Err(_) => {
                tracing::debug!(cause = "silent", "TanStack Source event stream failed");
                return Phase::Ended(FAILED);
            }
        };
        for line in lines {
            if self.reader.read(&line) {
                open.events += 1;
                self.pending.push_back(());
            }
        }
        Phase::Read(open)
    }

    /// The next change, or `None` once the stream is over.
    async fn next(&mut self) -> Option<()> {
        loop {
            if let Some(changed) = self.pending.pop_front() {
                return Some(changed);
            }
            let phase = std::mem::replace(&mut self.phase, Phase::Ended(Ending::Stop));
            self.phase = match phase {
                Phase::Connect => self.connect().await,
                Phase::Read(open) => self.read(open).await,
                Phase::Ended(Ending::Stop) => return None,
                Phase::Ended(Ending::Reconnect { healthy }) => {
                    self.failures = if healthy { 0 } else { self.failures + 1 };
                    if self.failures > MAX_FAILURES {
                        return None;
                    }
                    if self.failures > 0 {
                        backoff(self.failures).await;
                    }
                    Phase::Connect
                }
            };
        }
    }
}

fn backoff_delay(failures: u32, jitter: f64) -> Duration {
    let base = MAX_BACKOFF_MS.min(1_000u64.saturating_mul(2u64.saturating_pow(failures)));
    Duration::from_secs_f64(base as f64 * (0.5 + jitter / 2.0) / 1_000.0)
}

async fn backoff(failures: u32) {
    let jitter = getrandom::u64().map_or(1.0, |random| (random >> 11) as f64 / (1u64 << 53) as f64);
    tokio::time::sleep(backoff_delay(failures, jitter)).await;
}

/// Follows the pull request's live event stream: once when it first connects, so a reader catches
/// up, then once per change Source reports. Reconnects resume from the last event, so nothing in
/// between is lost. Ends quietly when Source refuses it; readers then poll.
///
/// This is the function `make` returns. `http_client` must follow no redirect.
pub fn make(
    http_client: HttpClient,
    credentials: Arc<TanStackSourceCredentials>,
) -> impl Fn(&PullRequestEventsInput) -> BoxStream<'static, ()> + Send + Sync {
    move |input| {
        let (Some(host), Some(repository)) = (
            tan_stack_source_host(&input.host),
            tan_stack_source_repository_path(&input.repository),
        ) else {
            return stream::empty().boxed();
        };
        let follow = Follow {
            http_client: Arc::clone(&http_client),
            credentials: Arc::clone(&credentials),
            target: PullRequestEventsInput {
                host: host.to_string(),
                repository,
                number: input.number,
            },
            reader: FrameReader::default(),
            failures: 0,
            pending: VecDeque::new(),
            phase: Phase::Connect,
        };
        stream::unfold(follow, |mut follow| async move {
            follow.next().await.map(|changed| (changed, follow))
        })
        .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::server_tan_stack_source_api::testing::{credentials, source};
    use super::*;

    // TS: tanStackSourceEvents.test.ts:6
    #[test]
    fn records_the_id_only_frames_and_reports_only_frames_with_an_event() {
        let mut reader = FrameReader::default();
        let lines = [
            ": ok",
            "",
            "id: 135",
            "",
            "id: 136",
            "event: item",
            "data: {\"type\":\"item\"}",
            "",
        ];
        assert_eq!(
            lines.map(|line| reader.read(line)),
            [false, false, false, false, false, false, false, true]
        );
        assert_eq!(reader.last_event_id.as_deref(), Some("136"));
    }

    #[test]
    fn splits_lines_across_chunks_at_any_line_ending() {
        let mut lines = Lines::default();
        assert_eq!(lines.push("\u{feff}a\r".as_bytes()), ["a"]);
        assert_eq!(lines.push(b"\nb\rc\n\nd"), ["b", "c", ""]);
        assert_eq!(lines.finish().as_deref(), Some("d"));
    }

    #[test]
    fn backs_off_between_half_and_all_of_a_doubling_delay() {
        assert_eq!(backoff_delay(1, 0.0), Duration::from_secs(1));
        assert_eq!(backoff_delay(1, 1.0), Duration::from_secs(2));
        assert_eq!(backoff_delay(6, 1.0), Duration::from_secs(60));
    }

    #[tokio::test]
    async fn catches_up_once_resumes_from_the_last_event_and_ends_when_refused() {
        let (client, seen) = source(vec![
            (
                200,
                Vec::new(),
                vec!["id: 7\nevent: item\n".to_string(), "\n".to_string()],
            ),
            (200, Vec::new(), vec!["event: item\n\n".to_string()]),
            (403, Vec::new(), Vec::new()),
        ]);
        let events = make(client, credentials());
        let changes: Vec<()> = events(&PullRequestEventsInput {
            host: "SOURCE.tanstack.com".to_string(),
            repository: "@acme/web".to_string(),
            number: 4,
        })
        .collect()
        .await;
        // The catch-up of the first connection, then one change from each.
        assert_eq!(changes.len(), 3);
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[0].url,
            "https://source.tanstack.com/api/v1/repos/acme/web/events?scope=pr&number=4"
        );
        let resumed: Vec<Option<&str>> = seen
            .iter()
            .map(|request| {
                request
                    .headers
                    .iter()
                    .find(|(name, _)| name == "last-event-id")
                    .map(|(_, value)| value.as_str())
            })
            .collect();
        assert_eq!(resumed, [None, Some("7"), Some("7")]);
    }

    #[tokio::test]
    async fn is_empty_for_a_host_or_repository_that_is_not_sources() {
        let (client, seen) = source(Vec::new());
        let events = make(client, credentials());
        for (host, repository) in [("github.com", "acme/web"), ("source.tanstack.com", "acme")] {
            let input = PullRequestEventsInput {
                host: host.to_string(),
                repository: repository.to_string(),
                number: 1,
            };
            assert_eq!(events(&input).count().await, 0);
        }
        assert!(seen.lock().unwrap().is_empty());
    }
}
