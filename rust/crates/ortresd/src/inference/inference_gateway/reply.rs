//! The body of a reply on its way to the client.

use std::io;
use std::time::Duration;

use axum::body::{Body, Bytes};
use futures::{StreamExt as _, stream};
use ortres_provider::provider_core::server_inference_gateway::InferenceApiProtocol;
use serde_json::json;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at};

use super::lease::Lease;
use super::namespace_tools::{NamespaceNames, ResponseRestorer};
use super::request_log::{InferenceRequestStatus, InferenceSignal};
use super::upstream::broken;
use super::watchdog::InferenceWatchdog;
use crate::inference_stops::InferenceStopReason;

/// A model may load or read a long prompt before its first content.
pub const FIRST_CONTENT_TIMEOUT: Duration = Duration::from_secs(300);
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const IDLE_CHECK: Duration = Duration::from_secs(5);

fn stop_message(reason: InferenceStopReason) -> (&'static str, &'static str) {
    match reason {
        InferenceStopReason::Loop => (
            "loop",
            "Ortres stopped this reply: the model kept repeating the same text.",
        ),
        InferenceStopReason::ReasoningLimit => (
            "reasoning-limit",
            "Ortres stopped this reply: the model reasoned at length without answering.",
        ),
        InferenceStopReason::Idle => (
            "idle",
            "Ortres stopped this reply: the model server stopped sending anything.",
        ),
    }
}

/// The protocol's own error event, so the harness ends the turn instead of taking it as done.
fn stop_notice(protocol: InferenceApiProtocol, reason: InferenceStopReason) -> Bytes {
    let (code, message) = stop_message(reason);
    let event = match protocol {
        InferenceApiProtocol::Responses => {
            let code = format!("t3_watchdog_{code}");
            let error = json!({ "type": "error", "code": code, "message": message });
            format!("event: error\ndata: {error}\n\n")
        }
        InferenceApiProtocol::Messages => {
            let error = json!({ "type": "api_error", "message": message });
            let error = json!({ "type": "error", "error": error });
            format!("event: error\ndata: {error}\n\n")
        }
        InferenceApiProtocol::ChatCompletions | InferenceApiProtocol::Completions => {
            let error = json!({ "message": message, "type": "t3_watchdog", "code": code });
            format!("data: {}\n\n", json!({ "error": error }))
        }
    };
    event.into()
}

enum Phase {
    Reading,
    /// The upstream ended or was stopped.
    Ending,
    Closing,
    Done,
}

enum Read {
    Chunk(Bytes),
    End,
    Broken,
    Idle,
}

pub struct Reply {
    lease: Lease,
    protocol: InferenceApiProtocol,
    succeeded: bool,
    /// Whether the meter has seen the body already.
    metered: bool,
    /// Only of a streamed reply, which alone can run away.
    watchdog: Option<InferenceWatchdog>,
    idle_checks: Option<Interval>,
    last_progress_at: i64,
    stopped: Option<InferenceStopReason>,
    restorer: Option<ResponseRestorer>,
    phase: Phase,
}

/// How a reply is to be passed on.
pub struct ReplyOptions {
    pub protocol: InferenceApiProtocol,
    pub succeeded: bool,
    pub streaming: bool,
    pub metered: bool,
    pub watching: bool,
    pub namespaces: Option<NamespaceNames>,
}

impl Reply {
    /// Of the body in `lease.upstream`.
    pub fn new(lease: Lease, options: ReplyOptions) -> Self {
        let checks_idle = options.watching && options.succeeded;
        let idle_checks = checks_idle.then(|| {
            let mut checks = interval_at(Instant::now() + IDLE_CHECK, IDLE_CHECK);
            checks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            checks
        });
        Self {
            last_progress_at: (lease.marks.admitted_at).unwrap_or(lease.asked.received_at),
            lease,
            protocol: options.protocol,
            succeeded: options.succeeded,
            metered: options.metered,
            watchdog: options.watching.then(InferenceWatchdog::default),
            idle_checks,
            stopped: None,
            restorer: (options.namespaces)
                .map(|names| ResponseRestorer::new(names, options.streaming)),
            phase: Phase::Reading,
        }
    }

    pub fn into_body(self) -> Body {
        Body::from_stream(stream::unfold(self, |mut reply| async move {
            let next = reply.next().await?;
            Some((next, reply))
        }))
    }

    async fn next(&mut self) -> Option<io::Result<Bytes>> {
        self.lease.replying = self.succeeded;
        loop {
            let passed = match self.phase {
                Phase::Reading => match self.read().await {
                    Read::Chunk(chunk) => self.pass(chunk),
                    Read::End => self.end_reading(),
                    Read::Idle => self.stop(InferenceStopReason::Idle),
                    Read::Broken => {
                        self.phase = Phase::Done;
                        let failed = InferenceRequestStatus::Failed;
                        self.lease.finish(failed, None).await;
                        return Some(Err(broken()));
                    }
                },
                Phase::Ending => {
                    self.phase = Phase::Closing;
                    let notice = self.stopped.map(|why| stop_notice(self.protocol, why));
                    notice.unwrap_or_default()
                }
                Phase::Closing => {
                    self.phase = Phase::Done;
                    let status = if self.stopped.is_none() && self.succeeded {
                        InferenceRequestStatus::Completed
                    } else {
                        InferenceRequestStatus::Failed
                    };
                    self.lease.finish(status, None).await;
                    return None;
                }
                Phase::Done => return None,
            };
            if !passed.is_empty() {
                return Some(Ok(passed));
            }
        }
    }

    async fn read(&mut self) -> Read {
        loop {
            let Some(upstream) = self.lease.upstream.as_mut() else {
                return Read::End;
            };
            let chunk = match self.idle_checks.as_mut() {
                None => Some(upstream.next().await),
                Some(checks) => tokio::select! {
                    biased;
                    _ = checks.tick() => None,
                    chunk = upstream.next() => Some(chunk),
                },
            };
            match chunk {
                Some(Some(Ok(chunk))) => return Read::Chunk(chunk),
                Some(Some(Err(_))) => return Read::Broken,
                Some(None) => return Read::End,
                None if self.is_idle() => return Read::Idle,
                None => {}
            }
        }
    }

    fn now(&self) -> i64 {
        (self.lease.gateway.parts.now_millis)()
    }

    fn is_idle(&self) -> bool {
        let limit = match self.lease.marks.first_content_at {
            None => FIRST_CONTENT_TIMEOUT,
            Some(_) => IDLE_TIMEOUT,
        };
        let idle = u128::try_from(self.now() - self.last_progress_at);
        idle.is_ok_and(|idle| idle > limit.as_millis())
    }

    /// What of `chunk` the client gets now. As in Node, the chunk that shows a runaway reply is
    /// left out.
    fn pass(&mut self, chunk: Bytes) -> Bytes {
        if !self.metered {
            let (mut moved, mut reason) = (false, None);
            let watchdog = &mut self.watchdog;
            let first = self.lease.meter.push(&chunk, &mut |channel, text| {
                if let Some(watchdog) = watchdog {
                    moved = true;
                    if reason.is_none() {
                        reason = watchdog.on_delta(channel, text);
                    }
                }
            });
            if first || moved {
                self.last_progress_at = self.now();
            }
            if first {
                self.lease.marks.first_content_at = Some(self.last_progress_at);
            }
            if let Some(reason) = reason {
                return self.stop(reason);
            }
        }
        match &mut self.restorer {
            Some(restorer) => restorer.push(chunk),
            None => chunk,
        }
    }

    fn stop(&mut self, reason: InferenceStopReason) -> Bytes {
        self.stopped = Some(reason);
        self.lease.signal = Some(InferenceSignal::Watchdog(reason));
        // The slot stays until the client has the notice.
        self.lease.upstream = None;
        self.end_reading()
    }

    fn end_reading(&mut self) -> Bytes {
        self.phase = Phase::Ending;
        let restorer = self.restorer.as_mut();
        restorer.map(ResponseRestorer::flush).unwrap_or_default()
    }
}
