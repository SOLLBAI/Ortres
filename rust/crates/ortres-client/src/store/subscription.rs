//! `rpc/client.ts`'s durable subscription: follows the live session, resubscribes after a wakeup
//! or a failure, and stops for good only with the connection.

use crate::connection::{Link, RpcError, Session};
use crate::supervisor::reducer::SupervisorConnectionPhase;
use serde_json::Value;
use std::time::Duration;

/// `connectionProjectionPhase`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Synchronizing,
    Disconnected,
    Ready,
}

pub(super) enum Input {
    Subscribe(Value),
    /// Ask again at once.
    Again,
    /// Nothing to follow until the next session or wakeup.
    Park,
}

pub(super) enum Flow {
    Continue,
    Resubscribe,
}

pub(super) enum Retry {
    Now,
    After(Duration),
    /// Wait for the next session or wakeup.
    Park,
}

pub(super) trait Subscription: Send {
    const METHOD: &'static str;

    fn phase(&mut self, phase: Phase);

    fn input(&mut self, session: &Session) -> impl Future<Output = Input> + Send;

    /// Applies one chunk; an item that cannot be read ends the stream as a defect does.
    fn receive(&mut self, session: &Session, items: Vec<Value>) -> Result<Flow, Unreadable>;

    fn failed(&mut self, error: &RpcError) -> Retry;
}

pub(super) struct Unreadable;

/// Consecutive failures by kind; each has its own ladder.
#[derive(Default)]
pub(super) struct Retries {
    stream: u32,
    pub expected: u32,
    pub defects: u32,
}

impl Retries {
    pub fn session_started(&mut self) {
        self.stream = 0;
        self.expected = 0;
    }

    pub fn received(&mut self) {
        self.expected = 0;
        self.defects = 0;
    }

    pub fn stream(&mut self) -> Retry {
        Retry::After(retry_delay(&mut self.stream))
    }

    pub fn expected(&mut self) -> Retry {
        Retry::After(retry_delay(&mut self.expected))
    }

    pub fn defect(&mut self) -> Retry {
        Retry::After(retry_delay(&mut self.defects))
    }
}

/// `subscriptionRetryDelay("250 millis", retries++)`
pub(super) fn retry_delay(retries: &mut u32) -> Duration {
    let delay = 250u64.saturating_mul(1 << (*retries).min(16)).min(30_000);
    *retries = retries.saturating_add(1);
    Duration::from_millis(delay)
}

pub(super) async fn follow<S: Subscription>(mut link: Link, mut subscription: S) {
    loop {
        link.resubscribe.mark_unchanged();
        let session = link.session.borrow_and_update().clone();
        let changed = match session {
            Some(session) => {
                subscription.phase(Phase::Ready);
                let follow = async {
                    loop {
                        attempt(&session, &mut subscription).await;
                    }
                };
                tokio::select! {
                    changed = link.session.changed() => changed,
                    changed = link.resubscribe.changed() => changed,
                    () = follow => return,
                }
            }
            None => {
                let phase = match link.state.borrow_and_update().phase {
                    SupervisorConnectionPhase::Connecting => Phase::Synchronizing,
                    SupervisorConnectionPhase::Connected => Phase::Ready,
                    _ => Phase::Disconnected,
                };
                subscription.phase(phase);
                tokio::select! {
                    changed = link.session.changed() => changed,
                    changed = link.state.changed() => changed,
                }
            }
        };
        if changed.is_err() {
            subscription.phase(Phase::Disconnected);
            return;
        }
    }
}

/// One subscription on a live session; returns when the next should start.
async fn attempt<S: Subscription>(session: &Session, subscription: &mut S) {
    let error = match subscription.input(session).await {
        Input::Again => return,
        Input::Park => return std::future::pending().await,
        Input::Subscribe(input) => match session.rpc().subscribe(S::METHOD, input).await {
            Err(error) => error,
            Ok(mut stream) => loop {
                match stream.next().await {
                    Some(Ok(items)) => match subscription.receive(session, items) {
                        Ok(Flow::Continue) => {}
                        Ok(Flow::Resubscribe) => return,
                        Err(Unreadable) => {
                            break RpcError::Die("The server sent an unreadable update.".into());
                        }
                    },
                    Some(Err(error)) => break error,
                    None => return std::future::pending().await,
                }
            },
        },
    };
    match subscription.failed(&error) {
        Retry::Now => {}
        Retry::After(delay) => tokio::time::sleep(delay).await,
        Retry::Park => std::future::pending().await,
    }
}
