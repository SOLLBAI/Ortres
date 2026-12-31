//! What the device hub answers beside the picture (`web/src/components/device/deviceHubApi.ts`):
//! the accessibility tree, the event log of a simulator and the fold of an Android device.

use std::time::Duration;

use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{AbortOnDrop, DeviceStreamTarget, EnvironmentHttp, HttpError};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const RETRY_DELAY: Duration = Duration::from_secs(3);
const MAX_TREE_BYTES: usize = 4 * 1024 * 1024;
const MAX_FOLD_BYTES: usize = 64 * 1024;
const MAX_EVENT_BYTES: usize = 1024 * 1024;
const VENDOR: [&str; 3] = ["api", "device-hub", "vendor"];

/// One line of a simulator's event log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub id: i64,
    pub timestamp: String,
    pub summary: String,
}

/// What the event log sent: the whole log again, or what is new.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogBatch {
    pub reset: bool,
    pub entries: Vec<LogEntry>,
}

/// The running event log of one simulator. Dropping it closes the stream.
pub struct DeviceEventLog {
    _task: AbortOnDrop,
}

impl DeviceEventLog {
    pub fn start(
        http: EnvironmentHttp,
        target: DeviceStreamTarget,
        runtime: &tokio::runtime::Handle,
    ) -> (Self, mpsc::UnboundedReceiver<LogBatch>) {
        let (batches, receiver) = mpsc::unbounded_channel();
        let task = runtime.spawn(follow(http, target, batches));
        let log = Self {
            _task: AbortOnDrop(task),
        };
        (log, receiver)
    }
}

impl EnvironmentHttp {
    /// serve-sim's accessibility tree of the screen: the status and the JSON body.
    pub async fn device_accessibility(
        &self,
        target: &DeviceStreamTarget,
    ) -> Result<(u16, Vec<u8>), HttpError> {
        let mut segments = VENDOR.to_vec();
        segments.extend(["serve-sim", "helper", target.device_id.as_str(), "ax"]);
        let query = [("hostId", target.host_id.as_str())];
        self.media(
            Method::GET,
            &segments,
            &query,
            None,
            MAX_TREE_BYTES,
            REQUEST_TIMEOUT,
        )
        .await
    }

    /// The fold of an Android device; with a `posture` (`closed` or `opened`) it is changed first.
    pub async fn device_fold(
        &self,
        target: &DeviceStreamTarget,
        posture: Option<&str>,
    ) -> Result<(u16, Vec<u8>), HttpError> {
        let mut segments = VENDOR.to_vec();
        segments.extend(["serve-emu", "api", "fold"]);
        let query = [
            ("device", target.device_id.as_str()),
            ("hostId", target.host_id.as_str()),
        ];
        let (method, body) = match posture {
            Some(posture) => {
                let body = json!({ "posture": posture }).to_string().into_bytes();
                (Method::POST, Some(("application/json".to_owned(), body)))
            }
            None => (Method::GET, None),
        };
        self.media(
            method,
            &segments,
            &query,
            body,
            MAX_FOLD_BYTES,
            REQUEST_TIMEOUT,
        )
        .await
    }
}

async fn follow(
    http: EnvironmentHttp,
    target: DeviceStreamTarget,
    batches: mpsc::UnboundedSender<LogBatch>,
) {
    let mut segments = VENDOR.to_vec();
    segments.extend(["serve-sim", "api", "event-log", "events"]);
    let query = [
        ("device", target.device_id.as_str()),
        ("limit", "100"),
        ("hostId", target.host_id.as_str()),
    ];
    loop {
        match http.media_stream(&segments, &query).await {
            Ok(mut response) => {
                let mut events = Events::default();
                while let Ok(Some(chunk)) = response.chunk().await {
                    for data in events.push(&chunk) {
                        if let Some(batch) = batch(&data)
                            && batches.send(batch).is_err()
                        {
                            return;
                        }
                    }
                }
            }
            // As an `EventSource`: a refusal ends it, a lost connection does not.
            Err(HttpError::UndeclaredStatus { .. }) => return,
            Err(_) => {}
        }
        tokio::time::sleep(RETRY_DELAY).await;
    }
}

/// Cuts the `data` of each event out of a `text/event-stream` answer.
#[derive(Default)]
struct Events {
    line: Vec<u8>,
    data: String,
}

impl Events {
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut complete = Vec::new();
        for &byte in chunk {
            if byte != b'\n' {
                // A line past the limit is cut, and then reads as no JSON.
                if self.line.len() < MAX_EVENT_BYTES {
                    self.line.push(byte);
                }
                continue;
            }
            let line = String::from_utf8_lossy(&self.line);
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                if !self.data.is_empty() {
                    complete.push(std::mem::take(&mut self.data));
                }
            } else if let Some(data) = line.strip_prefix("data:")
                && self.data.len() < MAX_EVENT_BYTES
            {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(data.strip_prefix(' ').unwrap_or(data));
            }
            self.line.clear();
        }
        complete
    }
}

fn entry(raw: &Value) -> Option<LogEntry> {
    let text = |key: &str| raw.get(key).and_then(Value::as_str);
    Some(LogEntry {
        id: raw.get("id")?.as_i64()?,
        timestamp: text("timestamp").unwrap_or_default().to_owned(),
        summary: text("summary")
            .or_else(|| text("msg"))
            .unwrap_or_default()
            .to_owned(),
    })
}

fn batch(data: &str) -> Option<LogBatch> {
    let value: Value = serde_json::from_str(data).ok()?;
    if let Some(events) = value.get("events").and_then(Value::as_array) {
        return Some(LogBatch {
            reset: true,
            entries: events.iter().filter_map(entry).collect(),
        });
    }
    Some(LogBatch {
        reset: false,
        entries: vec![entry(value.get("event")?)?],
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_events_of_a_stream_that_arrives_in_pieces() {
        let mut events = Events::default();
        assert!(
            events
                .push(b": hello\r\ndata: {\"events\":[{\"id\":1,")
                .is_empty()
        );
        let data = events.push(b"\"msg\":\"tap\"}]}\r\n\r\ndata: {\"event\":{\"id\":2}}\n\n");
        let batches: Vec<LogBatch> = data.iter().filter_map(|data| batch(data)).collect();
        assert_eq!(batches.len(), 2);
        assert!(batches[0].reset);
        assert_eq!(batches[0].entries[0].summary, "tap");
        assert!(!batches[1].reset);
        assert_eq!(batches[1].entries[0].id, 2);
    }
}
