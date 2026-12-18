#![allow(dead_code)]

//! Port of `apps/server/src/preview/SessionControl.ts`.

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use tokio::sync::{Notify, mpsc, oneshot};

const DEFAULT_INTERRUPTED_MESSAGE: &str =
    "Browser control changed. Refresh the snapshot before trying again.";

type SharedError = Arc<dyn std::error::Error + Send + Sync>;
type SharedUnit = Shared<BoxFuture<'static, ()>>;
type BoxJob = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// `BrowserControlInterrupted`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserControlInterrupted {
    pub message: String,
    pub reason: String,
}

impl std::fmt::Display for BrowserControlInterrupted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for BrowserControlInterrupted {}

fn control_error(message: &str, reason: &str) -> SharedError {
    Arc::new(BrowserControlInterrupted {
        message: message.to_string(),
        reason: reason.to_string(),
    })
}

fn default_interrupted() -> SharedError {
    control_error(DEFAULT_INTERRUPTED_MESSAGE, "interrupted")
}

fn closed_error() -> SharedError {
    control_error("This browser tab is closed.", "closed")
}

/// `settle`: work resolving to `()` with its result or error ignored.
fn settle<F, R>(work: F) -> SharedUnit
where
    F: Future<Output = R> + Send + 'static,
    R: Send + 'static,
{
    async move {
        let _ = work.await;
    }
    .boxed()
    .shared()
}

fn performance_now_ms() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

struct HumanEntry<A> {
    input: Option<A>,
    run: Box<dyn FnOnce(A) -> BoxFuture<'static, Result<(), SharedError>> + Send>,
}

type HumanEntrySlot<A> = Arc<Mutex<Option<HumanEntry<A>>>>;

struct LatestHuman {
    id: u64,
    viewer_id: String,
    key: String,
    entry: Box<dyn Any + Send>,
    result: Shared<BoxFuture<'static, Result<(), SharedError>>>,
}

struct State {
    agent_id: Option<String>,
    on_generation_change: Box<dyn Fn() + Send + Sync>,
    owner: Option<String>,
    epoch: u64,
    closed: bool,
    latest_human: Option<LatestHuman>,
    pending: Vec<SharedUnit>,
    handoff: Vec<SharedUnit>,
    next_entry_id: u64,
    pending_jobs: usize,
    tx: mpsc::UnboundedSender<BoxJob>,
}

struct Inner {
    state: Mutex<State>,
    idle: Notify,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn assert_open(state: &State) -> Result<(), SharedError> {
    if state.closed {
        Err(closed_error())
    } else {
        Ok(())
    }
}

fn change_owner(state: &mut State, owner: Option<String>) {
    state.latest_human = None;
    state.owner = owner;
    state.epoch += 1;
    (state.on_generation_change)();
}

fn agent_may_act_in(state: &State, agent_id: &str) -> bool {
    state.agent_id.is_none() || state.agent_id.as_deref() == Some(agent_id)
}

/// `SessionControl`. Clones share the same queue and ownership state.
#[derive(Clone)]
pub struct SessionControl {
    inner: Arc<Inner>,
}

impl SessionControl {
    /// `new SessionControl(agentId, onGenerationChange = () => {})`.
    pub fn new(
        agent_id: Option<&str>,
        on_generation_change: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<BoxJob>();
        let inner = Arc::new(Inner {
            state: Mutex::new(State {
                agent_id: agent_id.map(str::to_string),
                on_generation_change: Box::new(on_generation_change),
                owner: None,
                epoch: 0,
                closed: false,
                latest_human: None,
                pending: Vec::new(),
                handoff: Vec::new(),
                next_entry_id: 1,
                pending_jobs: 0,
                tx,
            }),
            idle: Notify::new(),
        });
        tokio::spawn(async move {
            while let Some(job) = rx.recv().await {
                job().await;
            }
        });
        Self { inner }
    }

    pub fn controller(&self) -> Option<String> {
        lock(&self.inner.state).owner.clone()
    }

    pub fn generation(&self) -> u64 {
        lock(&self.inner.state).epoch
    }

    fn enqueue<A, F, Fut>(
        &self,
        run: F,
    ) -> Pin<Box<dyn Future<Output = Result<A, SharedError>> + Send>>
    where
        A: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<A, SharedError>> + Send + 'static,
    {
        let inner = self.inner.clone();
        let (result_tx, result_rx) = oneshot::channel();
        {
            let mut state = lock(&inner.state);
            state.latest_human = None;
            state.pending_jobs += 1;
        }
        let job_inner = inner.clone();
        let job: BoxJob = Box::new(move || {
            let inner = job_inner.clone();
            Box::pin(async move {
                let result = run().await;
                let _ = result_tx.send(result);
                let pending = {
                    let mut state = lock(&inner.state);
                    std::mem::take(&mut state.pending)
                };
                for work in pending {
                    work.await;
                }
                let mut state = lock(&inner.state);
                state.pending_jobs = state.pending_jobs.saturating_sub(1);
                if state.pending_jobs == 0 {
                    drop(state);
                    inner.idle.notify_one();
                }
            })
        });
        {
            let state = lock(&inner.state);
            let _ = state.tx.send(job);
        }
        Box::pin(async move {
            match result_rx.await {
                Ok(result) => result,
                Err(_) => Err(default_interrupted()),
            }
        })
    }

    /// An action can respond before its navigation commits, while later actions still wait.
    pub fn track<F, R>(&self, work: F)
    where
        F: Future<Output = R> + Send + 'static,
        R: Send + 'static,
    {
        let settled = settle(work);
        lock(&self.inner.state).pending.push(settled);
    }

    /// Viewer input stays responsive, but control handoffs still drain its navigations.
    pub fn track_until_handoff<F, R>(&self, work: F)
    where
        F: Future<Output = R> + Send + 'static,
        R: Send + 'static,
    {
        let settled = settle(work);
        lock(&self.inner.state).handoff.push(settled);
    }

    fn action<A, Fut, F>(
        &self,
        allowed: Arc<dyn Fn(&State) -> bool + Send + Sync>,
        run: F,
        deadline_ms: Option<f64>,
    ) -> Pin<Box<dyn Future<Output = Result<A, SharedError>> + Send>>
    where
        A: Send + 'static,
        Fut: Future<Output = Result<A, SharedError>> + Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
    {
        let epoch = {
            let state = lock(&self.inner.state);
            if let Err(error) = assert_open(&state) {
                return Box::pin(async move { Err(error) });
            }
            if !allowed(&state) {
                return Box::pin(async move { Err(default_interrupted()) });
            }
            state.epoch
        };
        let inner = self.inner.clone();
        self.enqueue(move || {
            let inner = inner.clone();
            let allowed = allowed.clone();
            async move {
                {
                    let state = lock(&inner.state);
                    assert_open(&state)?;
                    if epoch != state.epoch || !allowed(&state) {
                        return Err(default_interrupted());
                    }
                }
                if let Some(deadline_ms) = deadline_ms
                    && performance_now_ms() >= deadline_ms
                {
                    let error: SharedError = Arc::new(std::io::Error::other(
                        "This browser request expired before it could start.",
                    ));
                    return Err(error);
                }
                run().await
            }
        })
    }

    pub fn agent_may_act(&self, agent_id: &str) -> bool {
        let state = lock(&self.inner.state);
        agent_may_act_in(&state, agent_id)
    }

    pub fn agent<A, F, Fut>(
        &self,
        agent_id: &str,
        run: F,
        deadline_ms: Option<f64>,
    ) -> Pin<Box<dyn Future<Output = Result<A, SharedError>> + Send>>
    where
        A: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<A, SharedError>> + Send + 'static,
    {
        {
            let state = lock(&self.inner.state);
            if !agent_may_act_in(&state, agent_id) {
                return Box::pin(async move {
                    Err(control_error(
                        "This tab belongs to another agent.",
                        "agentMismatch",
                    ))
                });
            }
            if state.owner.is_some() {
                return Box::pin(async move {
                    Err(control_error("A human controls this tab.", "humanControl"))
                });
            }
        }
        let agent_id = agent_id.to_string();
        self.action(
            Arc::new(move |state| agent_may_act_in(state, &agent_id) && state.owner.is_none()),
            run,
            deadline_ms,
        )
    }

    pub fn agent_can_act_now(&self, agent_id: &str) -> bool {
        let state = lock(&self.inner.state);
        agent_may_act_in(&state, agent_id) && state.owner.is_none()
    }

    /// Read without control or queueing so agents can observe without delaying human input.
    pub fn observe<A, F, Fut>(
        &self,
        run: F,
    ) -> Pin<Box<dyn Future<Output = Result<A, SharedError>> + Send>>
    where
        A: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<A, SharedError>> + Send + 'static,
    {
        if let Err(error) = assert_open(&lock(&self.inner.state)) {
            return Box::pin(async move { Err(error) });
        }
        Box::pin(run())
    }

    pub fn system<A, F, Fut>(
        &self,
        run: F,
    ) -> Pin<Box<dyn Future<Output = Result<A, SharedError>> + Send>>
    where
        A: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<A, SharedError>> + Send + 'static,
    {
        if let Err(error) = assert_open(&lock(&self.inner.state)) {
            return Box::pin(async move { Err(error) });
        }
        let inner = self.inner.clone();
        self.enqueue(move || {
            let inner = inner.clone();
            async move {
                {
                    let state = lock(&inner.state);
                    assert_open(&state)?;
                }
                run().await
            }
        })
    }

    pub fn human<A, F, Fut>(
        &self,
        viewer_id: &str,
        run: F,
    ) -> Pin<Box<dyn Future<Output = Result<A, SharedError>> + Send>>
    where
        A: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<A, SharedError>> + Send + 'static,
    {
        let viewer_id = viewer_id.to_string();
        self.action(
            Arc::new(move |state| state.owner.as_deref() == Some(viewer_id.as_str())),
            run,
            None,
        )
    }

    /// Merge into only adjacent waiting work with the same key.
    pub fn human_latest<A, F, Fut, M>(
        &self,
        viewer_id: &str,
        key: &str,
        input: A,
        run: F,
        merge: M,
    ) -> Pin<Box<dyn Future<Output = Result<(), SharedError>> + Send>>
    where
        A: Send + 'static,
        F: Fn(A) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), SharedError>> + Send + 'static,
        M: FnOnce(A, A) -> A + Send + 'static,
    {
        let closed_or_other = {
            let state = lock(&self.inner.state);
            state.closed || state.owner.as_deref() != Some(viewer_id)
        };
        if closed_or_other {
            let mut run_opt = Some(run);
            let mut input_opt = Some(input);
            return self.human(viewer_id, move || async move {
                match (run_opt.take(), input_opt.take()) {
                    (Some(run), Some(input)) => run(input).await,
                    _ => Ok(()),
                }
            });
        }

        let mut run_opt = Some(run);
        let mut input_opt = Some(input);
        let mut merge_opt = Some(merge);
        let mut merged_result: Option<Shared<BoxFuture<'static, Result<(), SharedError>>>> = None;
        let mut entry_to_publish: Option<(u64, HumanEntrySlot<A>)> = None;

        {
            let mut state = lock(&self.inner.state);
            if !state.closed && state.owner.as_deref() == Some(viewer_id) {
                if let Some(latest) = state.latest_human.as_ref()
                    && latest.viewer_id == viewer_id
                    && latest.key == key
                    && let Some(entry_arc) = latest.entry.downcast_ref::<HumanEntrySlot<A>>()
                {
                    let entry_arc = entry_arc.clone();
                    let result = latest.result.clone();
                    let mut merged = false;
                    if let Ok(mut guard) = entry_arc.lock()
                        && let Some(entry) = guard.as_mut()
                        && let Some(old_input) = entry.input.take()
                        && let Some(next_input) = input_opt.take()
                        && let Some(current_run) = run_opt.take()
                        && let Some(merge_fn) = merge_opt.take()
                    {
                        entry.input = Some(merge_fn(old_input, next_input));
                        entry.run = Box::new(move |value| Box::pin(current_run(value)));
                        merged = true;
                    }
                    if merged {
                        merged_result = Some(result);
                    }
                }
                if merged_result.is_none() {
                    let id = state.next_entry_id;
                    state.next_entry_id += 1;
                    if let (Some(current_run), Some(current_input)) =
                        (run_opt.take(), input_opt.take())
                    {
                        let entry_arc = Arc::new(Mutex::new(Some(HumanEntry {
                            input: Some(current_input),
                            run: Box::new(move |value| Box::pin(current_run(value))),
                        })));
                        entry_to_publish = Some((id, entry_arc));
                    }
                }
            }
        }

        if let Some(result) = merged_result {
            return Box::pin(result);
        }

        let Some((entry_id, entry_arc)) = entry_to_publish else {
            // Only possible if the entry disappeared between the owner check and here.
            let mut run_opt = run_opt;
            let mut input_opt = input_opt;
            return self.human(viewer_id, move || async move {
                match (run_opt.take(), input_opt.take()) {
                    (Some(run), Some(input)) => run(input).await,
                    _ => Ok(()),
                }
            });
        };

        let inner = self.inner.clone();
        let viewer_owned = viewer_id.to_string();
        let key_owned = key.to_string();
        let entry_for_job = entry_arc.clone();
        let action_future = self.human_owned(viewer_owned.clone(), move || async move {
            let entry = match entry_for_job.lock() {
                Ok(mut guard) => guard.take(),
                Err(poisoned) => poisoned.into_inner().take(),
            };
            let Some(entry) = entry else {
                return Ok(());
            };
            {
                let mut state = lock(&inner.state);
                if state
                    .latest_human
                    .as_ref()
                    .is_some_and(|latest| latest.id == entry_id)
                {
                    state.latest_human = None;
                }
            }
            let Some(input) = entry.input else {
                return Ok(());
            };
            (entry.run)(input).await
        });
        let shared = action_future.shared();
        {
            let mut state = lock(&self.inner.state);
            state.latest_human = Some(LatestHuman {
                id: entry_id,
                viewer_id: viewer_owned,
                key: key_owned,
                entry: Box::new(entry_arc),
                result: shared.clone(),
            });
        }
        Box::pin(shared)
    }

    fn human_owned<A, F, Fut>(
        &self,
        viewer_id: String,
        run: F,
    ) -> Pin<Box<dyn Future<Output = Result<A, SharedError>> + Send>>
    where
        A: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<A, SharedError>> + Send + 'static,
    {
        self.action(
            Arc::new(move |state| state.owner.as_deref() == Some(viewer_id.as_str())),
            run,
            None,
        )
    }

    pub fn take(
        &self,
        viewer_id: &str,
    ) -> Pin<Box<dyn Future<Output = Result<(), SharedError>> + Send>> {
        {
            let mut state = lock(&self.inner.state);
            if let Err(error) = assert_open(&state) {
                return Box::pin(async move { Err(error) });
            }
            if let Some(owner) = state.owner.as_deref()
                && owner != viewer_id
            {
                return Box::pin(async move {
                    Err(control_error(
                        "Another viewer controls this browser tab.",
                        "interrupted",
                    ))
                });
            }
            if state.owner.as_deref() != Some(viewer_id) {
                change_owner(&mut state, Some(viewer_id.to_string()));
            }
        }
        let viewer_owned = viewer_id.to_string();
        self.human_owned(viewer_owned, move || async move { Ok(()) })
    }

    pub fn release<F, Fut>(
        &self,
        viewer_id: &str,
        after_drain: F,
    ) -> Pin<Box<dyn Future<Output = Result<(), SharedError>> + Send>>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), SharedError>> + Send + 'static,
    {
        {
            let mut state = lock(&self.inner.state);
            if let Err(error) = assert_open(&state) {
                return Box::pin(async move { Err(error) });
            }
            if state.owner.as_deref() != Some(viewer_id) {
                return Box::pin(async move {
                    Err(control_error(
                        "Only the controlling viewer can release this browser tab.",
                        "interrupted",
                    ))
                });
            }
            change_owner(&mut state, None);
        }
        let inner = self.inner.clone();
        self.enqueue(move || {
            let inner = inner.clone();
            async move {
                let handoff = { lock(&inner.state).handoff.clone() };
                for settled in handoff {
                    settled.await;
                }
                after_drain().await
            }
        })
    }

    pub fn disconnect<F, Fut>(
        &self,
        viewer_id: &str,
        after_drain: F,
    ) -> Pin<Box<dyn Future<Output = Result<(), SharedError>> + Send>>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), SharedError>> + Send + 'static,
    {
        let should_release = {
            let state = lock(&self.inner.state);
            !state.closed && state.owner.as_deref() == Some(viewer_id)
        };
        if should_release {
            self.release(viewer_id, after_drain)
        } else {
            Box::pin(async move { Ok(()) })
        }
    }

    pub fn close(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        {
            let mut state = lock(&self.inner.state);
            if !state.closed {
                state.closed = true;
                change_owner(&mut state, None);
            }
        }
        let inner = self.inner.clone();
        Box::pin(async move {
            loop {
                let notified = inner.idle.notified();
                {
                    let state = lock(&inner.state);
                    if state.pending_jobs == 0 {
                        return;
                    }
                }
                notified.await;
            }
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::future::join_all;
    use tokio::sync::oneshot;

    type Events = Arc<Mutex<Vec<String>>>;

    fn new_control(agent_id: Option<&str>) -> SessionControl {
        SessionControl::new(agent_id, || {})
    }

    fn events() -> Events {
        Arc::new(Mutex::new(Vec::new()))
    }

    fn push(events: &Events, value: impl Into<String>) {
        match events.lock() {
            Ok(mut guard) => guard.push(value.into()),
            Err(poisoned) => poisoned.into_inner().push(value.into()),
        }
    }

    fn snapshot(events: &Events) -> Vec<String> {
        match events.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn signal() -> (
        oneshot::Sender<()>,
        Pin<Box<dyn Future<Output = ()> + Send>>,
    ) {
        let (tx, rx) = oneshot::channel();
        (
            tx,
            Box::pin(async move {
                let _ = rx.await;
            }),
        )
    }

    fn error_from<T: std::fmt::Debug>(result: Result<T, SharedError>) -> SharedError {
        match result {
            Ok(value) => panic!("expected an error, got {value:?}"),
            Err(error) => error,
        }
    }

    fn control_interrupted<T: std::fmt::Debug>(
        result: Result<T, SharedError>,
    ) -> BrowserControlInterrupted {
        let error = error_from(result);
        error
            .as_ref()
            .downcast_ref::<BrowserControlInterrupted>()
            .cloned()
            .expect("BrowserControlInterrupted")
    }

    fn ok<T>(result: Result<T, SharedError>) -> T {
        result.expect("operation succeeds")
    }

    #[tokio::test]
    async fn replaces_waiting_hover_work_without_changing_the_running_action_or_delaying_the_following_click()
     {
        let control = new_control(Some("agent"));
        ok(control.take("viewer").await);
        let (started_tx, started_rx) = oneshot::channel();
        let (finish_tx, finish_rx) = oneshot::channel();
        let events = events();
        let running_events = events.clone();
        let running = control.human("viewer", move || async move {
            push(&running_events, "running");
            let _ = started_tx.send(());
            let _ = finish_rx.await;
            Ok(())
        });
        let _ = started_rx.await.expect("started");
        let moves: Vec<_> = (0..120)
            .map(|position| {
                let events = events.clone();
                control.human_latest(
                    "viewer",
                    "hover:0",
                    (),
                    move |_| {
                        let events = events.clone();
                        async move {
                            push(&events, position.to_string());
                            Ok(())
                        }
                    },
                    |_, next| next,
                )
            })
            .collect();
        let click_events = events.clone();
        let click = control.human("viewer", move || async move {
            push(&click_events, "click");
            Ok(())
        });
        let _ = finish_tx.send(());
        ok(running.await);
        let results = join_all(moves).await;
        for result in results {
            ok(result);
        }
        ok(click.await);
        assert_eq!(snapshot(&events), strings(&["running", "119", "click"]));
    }

    #[tokio::test]
    async fn does_not_merge_waiting_hover_work_across_a_barrier_action() {
        for barrier in ["human", "system", "modifiers"] {
            let control = new_control(Some("agent"));
            ok(control.take("viewer").await);
            let (finish_tx, finish_rx) = oneshot::channel();
            let events = events();
            let running = control.human("viewer", move || async move {
                let _ = finish_rx.await;
                Ok(())
            });
            let before_events = events.clone();
            let before = control.human_latest(
                "viewer",
                "hover:0",
                (),
                move |_| {
                    let events = before_events.clone();
                    async move {
                        push(&events, "before");
                        Ok(())
                    }
                },
                |_, next| next,
            );
            let barrier_events = events.clone();
            let between: Pin<Box<dyn Future<Output = Result<(), SharedError>> + Send>> =
                if barrier == "modifiers" {
                    control.human_latest(
                        "viewer",
                        "hover:2",
                        (),
                        move |_| {
                            let events = barrier_events.clone();
                            async move {
                                push(&events, "barrier");
                                Ok(())
                            }
                        },
                        |_, next| next,
                    )
                } else if barrier == "system" {
                    control.system(move || async move {
                        push(&barrier_events, "barrier");
                        Ok(())
                    })
                } else {
                    control.human("viewer", move || async move {
                        push(&barrier_events, "barrier");
                        Ok(())
                    })
                };
            let after_events = events.clone();
            let after = control.human_latest(
                "viewer",
                "hover:0",
                (),
                move |_| {
                    let events = after_events.clone();
                    async move {
                        push(&events, "after");
                        Ok(())
                    }
                },
                |_, next| next,
            );
            let _ = finish_tx.send(());
            ok(running.await);
            ok(before.await);
            ok(between.await);
            ok(after.await);
            assert_eq!(
                snapshot(&events),
                strings(&["before", "barrier", "after"]),
                "barrier={barrier}"
            );
        }
    }

    #[tokio::test]
    async fn does_not_let_another_viewer_replace_or_split_the_owners_waiting_hover() {
        let control = new_control(Some("agent"));
        ok(control.take("viewer").await);
        let (finish_tx, finish_rx) = oneshot::channel();
        let events = events();
        let running = control.human("viewer", move || async move {
            let _ = finish_rx.await;
            Ok(())
        });
        let stale_events = events.clone();
        let stale = control.human_latest(
            "viewer",
            "hover",
            (),
            move |_| {
                let events = stale_events.clone();
                async move {
                    push(&events, "stale");
                    Ok(())
                }
            },
            |_, next| next,
        );
        let other_events = events.clone();
        let other = control.human_latest(
            "other",
            "hover",
            (),
            move |_| {
                let events = other_events.clone();
                async move {
                    push(&events, "other");
                    Ok(())
                }
            },
            |_, next| next,
        );
        let _ = control_interrupted(other.await);
        let latest_events = events.clone();
        let latest = control.human_latest(
            "viewer",
            "hover",
            (),
            move |_| {
                let events = latest_events.clone();
                async move {
                    push(&events, "latest");
                    Ok(())
                }
            },
            |_, next| next,
        );
        let _ = finish_tx.send(());
        ok(running.await);
        ok(stale.await);
        ok(latest.await);
        assert_eq!(snapshot(&events), strings(&["latest"]));
    }

    #[tokio::test]
    async fn does_not_revive_waiting_hover_work_after_handoff_and_retaking_control() {
        for handoff in ["release", "disconnect"] {
            let control = new_control(Some("agent"));
            ok(control.take("viewer").await);
            let (started_tx, started_rx) = oneshot::channel();
            let (finish_tx, finish_rx) = oneshot::channel();
            let events = events();
            let running = control.human("viewer", move || async move {
                let _ = started_tx.send(());
                let _ = finish_rx.await;
                Ok(())
            });
            let _ = started_rx.await.expect("started");
            let stale_events = events.clone();
            let stale = control.human_latest(
                "viewer",
                "hover",
                (),
                move |_| {
                    let events = stale_events.clone();
                    async move {
                        push(&events, "stale");
                        Ok(())
                    }
                },
                |_, next| next,
            );
            let released: Pin<Box<dyn Future<Output = Result<(), SharedError>> + Send>> =
                if handoff == "release" {
                    control.release("viewer", || async { Ok(()) })
                } else {
                    control.disconnect("viewer", || async { Ok(()) })
                };
            let retaken = control.take("viewer");
            let fresh_events = events.clone();
            let fresh = control.human_latest(
                "viewer",
                "hover",
                (),
                move |_| {
                    let events = fresh_events.clone();
                    async move {
                        push(&events, "fresh");
                        Ok(())
                    }
                },
                |_, next| next,
            );
            let latest_events = events.clone();
            let latest = control.human_latest(
                "viewer",
                "hover",
                (),
                move |_| {
                    let events = latest_events.clone();
                    async move {
                        push(&events, "latest");
                        Ok(())
                    }
                },
                |_, next| next,
            );
            let _ = finish_tx.send(());
            ok(running.await);
            let _ = control_interrupted(stale.await);
            ok(released.await);
            ok(retaken.await);
            ok(fresh.await);
            ok(latest.await);
            assert_eq!(snapshot(&events), strings(&["latest"]), "handoff={handoff}");
        }
    }

    #[tokio::test]
    async fn rejects_every_caller_of_a_merged_hover_when_the_tab_closes() {
        let control = new_control(Some("agent"));
        ok(control.take("viewer").await);
        let (started_tx, started_rx) = oneshot::channel();
        let (finish_tx, finish_rx) = oneshot::channel();
        let events = events();
        let running = control.human("viewer", move || async move {
            let _ = started_tx.send(());
            let _ = finish_rx.await;
            Ok(())
        });
        let _ = started_rx.await.expect("started");
        let waiting: Vec<_> = [1, 2]
            .into_iter()
            .map(|position| {
                let events = events.clone();
                control.human_latest(
                    "viewer",
                    "hover",
                    (),
                    move |_| {
                        let events = events.clone();
                        async move {
                            push(&events, format!("hover {position}"));
                            Ok(())
                        }
                    },
                    |_, next| next,
                )
            })
            .collect();
        let closed = control.close();
        let after_close_events = events.clone();
        let after_close = control.human_latest(
            "viewer",
            "hover",
            (),
            move |_| {
                let events = after_close_events.clone();
                async move {
                    push(&events, "after close");
                    Ok(())
                }
            },
            |_, next| next,
        );
        let after_close_error = error_from(after_close.await);
        assert!(after_close_error.to_string().contains("closed"));
        let _ = finish_tx.send(());
        ok(running.await);
        for waiting_result in waiting {
            let error = error_from(waiting_result.await);
            assert!(error.to_string().contains("closed"));
        }
        closed.await;
        assert_eq!(snapshot(&events), Vec::<String>::new());
    }

    #[tokio::test]
    async fn shares_a_merged_dispatch_failure_and_accepts_fresh_hover_work_afterwards() {
        let control = new_control(Some("agent"));
        ok(control.take("viewer").await);
        let (finish_tx, finish_rx) = oneshot::channel();
        let events = events();
        let running = control.human("viewer", move || async move {
            let _ = finish_rx.await;
            Ok(())
        });
        let first_events = events.clone();
        let first = control.human_latest(
            "viewer",
            "hover",
            (),
            move |_| {
                let events = first_events.clone();
                async move {
                    push(&events, "superseded");
                    Ok(())
                }
            },
            |_, next| next,
        );
        let last = control.human_latest(
            "viewer",
            "hover",
            (),
            move |_| async move {
                Err(Arc::new(std::io::Error::other("dispatch failed")) as SharedError)
            },
            |_, next| next,
        );
        let _ = finish_tx.send(());
        ok(running.await);
        assert_eq!(error_from(first.await).to_string(), "dispatch failed");
        assert_eq!(error_from(last.await).to_string(), "dispatch failed");
        let recovered_events = events.clone();
        ok(control
            .human_latest(
                "viewer",
                "hover",
                (),
                move |_| {
                    let events = recovered_events.clone();
                    async move {
                        push(&events, "recovered");
                        Ok(())
                    }
                },
                |_, next| next,
            )
            .await);
        assert_eq!(snapshot(&events), strings(&["recovered"]));
    }

    #[tokio::test]
    async fn waits_for_tracked_navigation_before_dispatching_the_latest_human_hover() {
        let control = new_control(Some("agent"));
        ok(control.take("viewer").await);
        let (committed_tx, committed_rx) = oneshot::channel();
        let events = events();
        let navigation_control = control.clone();
        let navigation_events = events.clone();
        let navigation = control.human("viewer", move || async move {
            navigation_control.track(async move {
                let _ = committed_rx.await;
                push(&navigation_events, "navigation committed");
            });
            Ok::<&'static str, SharedError>("started")
        });
        let first_events = events.clone();
        let first = control.human_latest(
            "viewer",
            "hover",
            (),
            move |_| {
                let events = first_events.clone();
                async move {
                    push(&events, "superseded");
                    Ok(())
                }
            },
            |_, next| next,
        );
        let latest_events = events.clone();
        let latest = control.human_latest(
            "viewer",
            "hover",
            (),
            move |_| {
                let events = latest_events.clone();
                async move {
                    push(&events, "latest");
                    Ok(())
                }
            },
            |_, next| next,
        );
        assert_eq!(ok(navigation.await), "started");
        assert_eq!(snapshot(&events), Vec::<String>::new());
        let _ = committed_tx.send(());
        for result in join_all([first, latest]).await {
            ok(result);
        }
        assert_eq!(
            snapshot(&events),
            strings(&["navigation committed", "latest"])
        );
    }

    #[tokio::test]
    async fn returns_an_action_result_before_tracked_navigation_but_drains_it_before_queued_actions()
     {
        let control = new_control(Some("agent"));
        let (committed_tx, committed_rx) = oneshot::channel();
        let events = events();
        let navigation_control = control.clone();
        let navigation_events = events.clone();
        let navigation = control.agent(
            "agent",
            move || async move {
                navigation_control.track(async move {
                    let _ = committed_rx.await;
                    push(&navigation_events, "navigation committed");
                });
                Ok::<&'static str, SharedError>("started")
            },
            None,
        );
        let next_events = events.clone();
        let next = control.agent(
            "agent",
            move || async move {
                push(&next_events, "next action");
                Ok(())
            },
            None,
        );
        assert_eq!(ok(navigation.await), "started");
        assert_eq!(snapshot(&events), Vec::<String>::new());
        let _ = committed_tx.send(());
        ok(next.await);
        assert_eq!(
            snapshot(&events),
            strings(&["navigation committed", "next action"])
        );
    }

    #[tokio::test]
    async fn handles_tracked_navigation_failures_without_poisoning_the_next_action() {
        let control = new_control(Some("agent"));
        let (committed_tx, committed_rx) = oneshot::channel::<()>();
        let navigation_control = control.clone();
        let navigation = control.agent(
            "agent",
            move || async move {
                navigation_control.track(async move {
                    let _ = committed_rx.await;
                });
                Ok(())
            },
            None,
        );
        ok(navigation.await);
        drop(committed_tx);
        let resumed = control.agent(
            "agent",
            move || async move { Ok::<&'static str, SharedError>("resumed") },
            None,
        );
        assert_eq!(ok(resumed.await), "resumed");
    }

    #[tokio::test]
    async fn only_lets_the_assigned_agent_act_and_restores_it_after_human_control() {
        let control = new_control(Some("agent-a"));
        let wrong = control.agent(
            "agent-b",
            move || async move { Ok::<&'static str, SharedError>("wrong agent") },
            None,
        );
        let _ = control_interrupted(wrong.await);
        let first = control.agent(
            "agent-a",
            move || async move { Ok::<&'static str, SharedError>("first") },
            None,
        );
        assert_eq!(ok(first.await), "first");
        ok(control.take("viewer-a").await);
        let racing = control.agent(
            "agent-a",
            move || async move { Ok::<&'static str, SharedError>("racing") },
            None,
        );
        let _ = control_interrupted(racing.await);
        let typed = control.human("viewer-a", move || async move {
            Ok::<&'static str, SharedError>("typed")
        });
        assert_eq!(ok(typed.await), "typed");
        ok(control.release("viewer-a", || async { Ok(()) }).await);
        let resumed = control.agent(
            "agent-a",
            move || async move { Ok::<&'static str, SharedError>("resumed") },
            None,
        );
        assert_eq!(ok(resumed.await), "resumed");
        let wrong_again = control.agent(
            "agent-b",
            move || async move { Ok::<&'static str, SharedError>("wrong agent") },
            None,
        );
        let _ = control_interrupted(wrong_again.await);
    }

    #[tokio::test]
    async fn drains_running_work_before_takeover_and_cancels_previously_queued_agent_actions() {
        let control = new_control(Some("agent"));
        let (started_tx, started_rx) = oneshot::channel();
        let (finish_tx, finish_rx) = oneshot::channel();
        let events = events();
        let running_events = events.clone();
        let running = control.agent(
            "agent",
            move || async move {
                push(&running_events, "agent started");
                let _ = started_tx.send(());
                let _ = finish_rx.await;
                push(&running_events, "agent finished");
                Ok(())
            },
            None,
        );
        let _ = started_rx.await.expect("started");
        let queued_events = events.clone();
        let queued = control.agent(
            "agent",
            move || async move {
                push(&queued_events, "stale agent action");
                Ok(())
            },
            None,
        );
        let takeover = control.take("viewer");
        let typing_events = events.clone();
        let typing = control.human("viewer", move || async move {
            push(&typing_events, "human typed");
            Ok(())
        });
        let late = control.agent(
            "agent",
            move || async move { Ok::<&'static str, SharedError>("late action") },
            None,
        );
        let _ = control_interrupted(late.await);
        assert_eq!(snapshot(&events), strings(&["agent started"]));
        let _ = finish_tx.send(());
        ok(running.await);
        let _ = control_interrupted(queued.await);
        ok(takeover.await);
        ok(typing.await);
        assert_eq!(
            snapshot(&events),
            strings(&["agent started", "agent finished", "human typed"])
        );
    }

    #[tokio::test]
    async fn does_not_let_a_second_viewer_steal_type_release_or_disconnect_the_owner() {
        let control = new_control(Some("agent"));
        let takeover = control.take("viewer-a");
        let second_take = control.take("viewer-b");
        let second_take_error = control_interrupted(second_take.await);
        assert!(second_take_error.message.contains("Another viewer"));
        ok(takeover.await);
        let wrong = control.human("viewer-b", move || async move {
            Ok::<&'static str, SharedError>("wrong viewer")
        });
        let _ = control_interrupted(wrong.await);
        let wrong_release = control.release("viewer-b", || async { Ok(()) });
        let wrong_release_error = control_interrupted(wrong_release.await);
        assert!(
            wrong_release_error
                .message
                .contains("Only the controlling viewer")
        );
        ok(control.disconnect("viewer-b", || async { Ok(()) }).await);
        assert_eq!(control.controller(), Some("viewer-a".to_string()));
        let controlled = control.human("viewer-a", move || async move {
            Ok::<&'static str, SharedError>("still controlled")
        });
        assert_eq!(ok(controlled.await), "still controlled");
    }

    #[tokio::test]
    async fn invalidates_queued_human_actions_and_refs_when_a_viewer_disconnects() {
        let invalidations = Arc::new(AtomicUsize::new(0));
        let invalidations_for_control = invalidations.clone();
        let control = SessionControl::new(Some("agent"), move || {
            invalidations_for_control.fetch_add(1, Ordering::SeqCst);
        });
        ok(control.take("viewer").await);
        let (started_tx, started_rx) = oneshot::channel();
        let (finish_tx, finish_rx) = oneshot::channel();
        let events = events();
        let running_events = events.clone();
        let running = control.human("viewer", move || async move {
            let _ = started_tx.send(());
            let _ = finish_rx.await;
            push(&running_events, "human finished");
            Ok(())
        });
        let _ = started_rx.await.expect("started");
        let queued_events = events.clone();
        let queued = control.human("viewer", move || async move {
            push(&queued_events, "stale human action");
            Ok(())
        });
        let disconnected = control.disconnect("viewer", || async { Ok(()) });
        let resumed_events = events.clone();
        let resumed = control.agent(
            "agent",
            move || async move {
                push(&resumed_events, "agent resumed");
                Ok(())
            },
            None,
        );
        assert_eq!(control.generation(), 2);
        assert_eq!(invalidations.load(Ordering::SeqCst), 2);
        let _ = finish_tx.send(());
        ok(running.await);
        let _ = control_interrupted(queued.await);
        ok(disconnected.await);
        ok(resumed.await);
        assert_eq!(
            snapshot(&events),
            strings(&["human finished", "agent resumed"])
        );
    }

    #[tokio::test]
    async fn does_not_revive_stale_actions_when_takeover_is_released_before_running_work_finishes()
    {
        let control = new_control(Some("agent"));
        let (started_tx, started_rx) = oneshot::channel();
        let (finish_tx, finish_rx) = oneshot::channel();
        let running = control.agent(
            "agent",
            move || async move {
                let _ = started_tx.send(());
                let _ = finish_rx.await;
                Ok(())
            },
            None,
        );
        let _ = started_rx.await.expect("started");
        let stale_agent = control.agent(
            "agent",
            move || async move { Ok::<&'static str, SharedError>("stale") },
            None,
        );
        let takeover = control.take("viewer");
        let stale_human = control.human("viewer", move || async move {
            Ok::<&'static str, SharedError>("stale")
        });
        let release = control.release("viewer", || async { Ok(()) });
        let resumed = control.agent(
            "agent",
            move || async move { Ok::<&'static str, SharedError>("fresh") },
            None,
        );
        let _ = finish_tx.send(());
        ok(running.await);
        let _ = control_interrupted(stale_agent.await);
        let _ = control_interrupted(takeover.await);
        let _ = control_interrupted(stale_human.await);
        ok(release.await);
        assert_eq!(ok(resumed.await), "fresh");
    }

    #[tokio::test]
    async fn closes_after_running_work_finishes_and_never_runs_queued_or_new_actions() {
        let control = new_control(Some("agent"));
        let (started_tx, started_rx) = oneshot::channel();
        let (finish_tx, finish_rx) = oneshot::channel();
        let running = control.agent(
            "agent",
            move || async move {
                let _ = started_tx.send(());
                let _ = finish_rx.await;
                Ok::<&'static str, SharedError>("finished")
            },
            None,
        );
        let _ = started_rx.await.expect("started");
        let queued = control.agent(
            "agent",
            move || async move { Ok::<&'static str, SharedError>("stale") },
            None,
        );
        let closed = control.close();
        let take = control.take("viewer");
        let take_error = error_from(take.await);
        assert!(take_error.to_string().contains("closed"));
        let new_action = control.agent(
            "agent",
            move || async move { Ok::<&'static str, SharedError>("new") },
            None,
        );
        let new_error = error_from(new_action.await);
        assert!(new_error.to_string().contains("closed"));
        let _ = finish_tx.send(());
        assert_eq!(ok(running.await), "finished");
        let queued_error = error_from(queued.await);
        assert!(queued_error.to_string().contains("closed"));
        closed.await;
        ok(control.disconnect("viewer", || async { Ok(()) }).await);
        control.close().await;
        assert_eq!(control.generation(), 1);
    }

    #[tokio::test]
    async fn lets_any_agent_act_on_a_tab_no_agent_opened_but_only_while_no_human_controls_it() {
        let control = new_control(None);
        let acted = control.agent(
            "agent-a",
            move || async move { Ok::<&'static str, SharedError>("acted") },
            None,
        );
        assert_eq!(ok(acted.await), "acted");
        ok(control.take("viewer-a").await);
        let racing = control.agent(
            "agent-a",
            move || async move { Ok::<&'static str, SharedError>("racing") },
            None,
        );
        let racing_error = control_interrupted(racing.await);
        assert_eq!(racing_error.reason, "humanControl");
        let observed =
            control.observe(move || async move { Ok::<&'static str, SharedError>("read") });
        assert_eq!(ok(observed.await), "read");
        ok(control.release("viewer-a", || async { Ok(()) }).await);
        let acted_b = control.agent(
            "agent-b",
            move || async move { Ok::<&'static str, SharedError>("acted") },
            None,
        );
        assert_eq!(ok(acted_b.await), "acted");
    }
}
