//! `monitorConnectedLease` and `awaitSilentSocket`: decides whether a live socket still works
//! after a wakeup, a network change or a retry.

use super::driver::{Signals, next_signal};
use super::session::Session;
use crate::supervisor::reducer::{
    ConnectionAttemptError, ConnectionRouteKind, FRAME_CHECK_EVERY_MS,
    QUICK_CONNECTION_PROBE_TIMEOUT_MS, SILENT_SOCKET_CHECK_AFTER_MS,
    SILENT_SOCKET_RECHECK_EVERY_MS, SupervisorSignal, connected_lease_end, is_foreground_probe,
    is_long_resume, probe_timeout_ms, remaining_silence_ms,
};
use futures::future::BoxFuture;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::{Instant, sleep, sleep_until};

pub(super) struct Monitor<'a> {
    pub session: &'a Session,
    pub route: ConnectionRouteKind,
    pub retry_requested: &'a AtomicBool,
    pub probe_unanswered: &'a mut bool,
}

#[derive(PartialEq, Eq)]
enum Socket {
    Silent,
    Alive,
}

impl Monitor<'_> {
    /// A probe answers an explicit retry here, so the retry must not also reset the backoff of a
    /// later, unrelated failure.
    async fn take_signal(&self, signals: &mut Signals) -> SupervisorSignal {
        let signal = next_signal(signals).await;
        if signal == SupervisorSignal::RetryRequested {
            self.retry_requested.store(false, Ordering::Release);
        }
        signal
    }

    /// Runs until the session should end: `Ok(true)` replaces it with a fresh retry ladder.
    pub async fn run(mut self, signals: &mut Signals) -> Result<bool, ConnectionAttemptError> {
        loop {
            let signal = self.take_signal(signals).await;
            if let Some(end) = connected_lease_end(&signal, false) {
                return Ok(end.resets_retry());
            }
            if let Some(timeout) = probe_timeout_ms(&signal, Some(self.route))
                && let Some(reset) = self.check(&signal, timeout, signals).await?
            {
                return Ok(reset);
            }
        }
    }

    async fn check(
        &mut self,
        signal: &SupervisorSignal,
        timeout_ms: u64,
        signals: &mut Signals,
    ) -> Result<Option<bool>, ConnectionAttemptError> {
        *self.probe_unanswered = true;
        let session = self.session;
        let route = self.route;
        let silence = |long_resume| -> BoxFuture<'_, Socket> {
            Box::pin(await_silent_socket(session, route, long_resume))
        };
        let timeout = Duration::from_millis(timeout_ms);
        let mut probe: BoxFuture<'_, _> = Box::pin(session.probe());
        // A busy server can miss one foreground probe while the socket is still healthy, so only
        // the follow-up's miss replaces the session.
        let mut tolerates_miss = is_foreground_probe(signal);
        let mut long_resume = is_long_resume(signal);
        let mut socket_check = (!is_foreground_probe(signal)).then(|| silence(long_resume));
        // A signal during a running check needs a fresh one only if the running one sees a frame.
        let mut recheck = false;
        let mut long_resume_started = Instant::now();
        let mut deadline = long_resume_started + timeout;
        loop {
            let socket = async {
                match socket_check.as_mut() {
                    Some(check) => check.await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                result = &mut probe => {
                    if result.is_ok() {
                        *self.probe_unanswered = false;
                    }
                    return result.map(|()| None);
                }
                signal = self.take_signal(signals) => {
                    if let Some(end) = connected_lease_end(&signal, false) {
                        return Ok(Some(end.resets_retry()));
                    }
                    let Some(signal_timeout) = probe_timeout_ms(&signal, Some(route)) else {
                        continue;
                    };
                    if is_long_resume(&signal) && !long_resume {
                        long_resume = true;
                        long_resume_started = Instant::now();
                    }
                    if !is_foreground_probe(&signal) {
                        // A retry or network signal wants a definite answer.
                        tolerates_miss = false;
                        if socket_check.is_some() {
                            recheck = true;
                        } else {
                            socket_check = Some(silence(long_resume));
                            recheck = false;
                        }
                    }
                    deadline =
                        deadline.min(Instant::now() + Duration::from_millis(signal_timeout));
                }
                () = sleep_until(deadline) => {
                    if tolerates_miss {
                        tolerates_miss = false;
                        probe = Box::pin(session.probe());
                        deadline = Instant::now() + timeout;
                    } else if long_resume {
                        // A long suspension leaves the socket suspect even while offline.
                        return Ok(Some(true));
                    } else {
                        return Err(ConnectionAttemptError::health_check_timeout(session.label()));
                    }
                }
                state = socket => {
                    // The host is reachable but the socket is dead: replace it at once.
                    if state == Socket::Silent {
                        return Ok(Some(true));
                    }
                    if long_resume {
                        deadline = deadline.max(
                            long_resume_started
                                + Duration::from_millis(QUICK_CONNECTION_PROBE_TIMEOUT_MS),
                        );
                    }
                    socket_check = recheck.then(|| silence(long_resume));
                    recheck = false;
                }
            }
        }
    }
}

async fn await_silent_socket(
    session: &Session,
    route: ConnectionRouteKind,
    long_resume: bool,
) -> Socket {
    let started = Instant::now();
    sleep(Duration::from_millis(SILENT_SOCKET_CHECK_AFTER_MS)).await;
    // Frames that queued during a suspension have drained by now, so a later one shows the path
    // still works.
    let before = session.inbound_frames();
    let silent = || session.inbound_frames() == before;
    let frame_arrives = async {
        while silent() {
            sleep(Duration::from_millis(FRAME_CHECK_EVERY_MS)).await;
        }
    };
    let host_answers = async {
        // A radio still waking up can fail one check.
        while !session.http().host_answers(session.environment_id()).await {
            sleep(Duration::from_millis(SILENT_SOCKET_RECHECK_EVERY_MS)).await;
        }
        let silent_for = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let remaining = remaining_silence_ms(Some(route), long_resume, silent_for);
        sleep(Duration::from_millis(remaining)).await;
    };
    tokio::select! {
        () = frame_arrives => Socket::Alive,
        () = host_answers => if silent() { Socket::Silent } else { Socket::Alive },
    }
}
