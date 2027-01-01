//! Marking the thread on screen as read, as `ThreadVisitWatermark.tsx` does.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use ortres_client::thread_visits::{ThreadOpens, ThreadVisitTracker, Visit, VisitStep};

use super::view::TimelineView;
use crate::live::{self, Live};

/// When this window last told the server that a thread was opened.
#[derive(Default)]
struct Opens(ThreadOpens);

impl Global for Opens {}

#[derive(Default)]
pub struct Visits {
    /// By thread id.
    tracker: Option<(String, ThreadVisitTracker)>,
    /// Counts the sessions with the server: a refused visit is sent again in the next one.
    connection: u64,
    was_connected: bool,
    wait: Option<Task<()>>,
}

fn now_ms() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
    })
}

/// Whether the caller is the one that tells the server of this open of a thread.
pub fn claim(thread_id: &str, cx: &mut App) -> bool {
    cx.default_global::<Opens>().0.claim(thread_id, now_ms())
}

impl TimelineView {
    /// Looks again when the window gets or loses the keyboard.
    pub fn follow_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let changed = cx.observe_window_activation(window, |this, _, cx| this.visit(cx));
        self._subscriptions.push(changed);
    }

    /// Sends what the tracker says, while a window of the app is in front.
    pub(super) fn visit(&mut self, cx: &mut Context<Self>) {
        self.visits.wait = None;
        let is_connected =
            Live::get(cx).and_then(Live::connection) == Some(ConnectionStatus::Connected);
        if is_connected && !self.visits.was_connected {
            self.visits.connection += 1;
        }
        self.visits.was_connected = is_connected;
        if !is_connected || cx.active_window().is_none() {
            return;
        }
        let shown = self.shown.projection.as_ref();
        let Some(id) = shown.and_then(|shown| shown.thread.str("id")) else {
            return;
        };
        let id = id.to_owned();
        let shell = Live::get(cx).and_then(Live::shell);
        let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
        let row = snapshot.and_then(|snapshot| {
            let mut threads = snapshot.threads.iter();
            threads.find(|row| row.id() == id).cloned()
        });
        let Some(row) = row else {
            return;
        };
        let now = now_ms();
        if self
            .visits
            .tracker
            .as_ref()
            .is_none_or(|(held, _)| *held != id)
        {
            let open = cx.default_global::<Opens>().0.claim(&id, now);
            self.visits.tracker = Some((id.clone(), ThreadVisitTracker::new(open)));
        }
        let connection = self.visits.connection;
        let Some((_, tracker)) = &mut self.visits.tracker else {
            return;
        };
        match tracker.next(&row, now, connection) {
            VisitStep::Idle => {}
            VisitStep::Send(visit) => self.send_visit(&id, visit, cx),
            VisitStep::Wait(ms) => {
                let wait = Duration::from_millis(u64::try_from(ms).unwrap_or_default());
                self.visits.wait = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update(cx, |this, cx| this.visit(cx));
                }));
            }
        }
    }

    fn send_visit(&mut self, thread_id: &str, visit: Visit, cx: &mut Context<Self>) {
        let Some(command) = visit.command(thread_id) else {
            return;
        };
        let thread_id = thread_id.to_owned();
        live::call(
            cx,
            "orchestration.dispatchCommand",
            command,
            move |this, result, _| {
                if let Some((held, tracker)) = &mut this.visits.tracker
                    && *held == thread_id
                {
                    tracker.answered(&visit, result.is_ok());
                }
            },
        );
    }
}
