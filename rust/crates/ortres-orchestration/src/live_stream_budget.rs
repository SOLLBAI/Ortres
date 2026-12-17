use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};

use futures::{Stream, StreamExt};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

pub const LIVE_STREAM_MAX_ITEMS: usize = 1_000;
pub const LIVE_STREAM_MAX_SERIALIZED_BYTES: usize = 8 * 1024 * 1024;

const LIVE_STREAM_BUFFER_FULL_MESSAGE: &str =
    "The live event buffer is full. Resume from the last received sequence.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveStreamBufferError {
    pub message: String,
}

impl fmt::Display for LiveStreamBufferError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for LiveStreamBufferError {}

fn buffer_full_error() -> LiveStreamBufferError {
    LiveStreamBufferError {
        message: LIVE_STREAM_BUFFER_FULL_MESSAGE.to_owned(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedLiveItem<A> {
    pub value: A,
    pub serialized_bytes: usize,
    id: u64,
}

fn serialized_sizes<A: Serialize + ?Sized>(value: &A) -> usize {
    match serde_json::to_vec(value) {
        Ok(bytes) => bytes.len(),
        Err(_) => 0,
    }
}

pub fn serialized_size<A: Serialize + ?Sized>(value: &A) -> usize {
    serialized_sizes(value)
}

fn sequence_of<A: Serialize>(value: &A) -> f64 {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.get("sequence").and_then(Value::as_f64))
        .unwrap_or(f64::NAN)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveStreamLimits {
    pub max_items: Option<usize>,
    pub max_serialized_bytes: Option<usize>,
}

struct BudgetState {
    failure: Option<LiveStreamBufferError>,
    retained: HashMap<u64, usize>,
    retained_serialized_bytes: usize,
    next_id: u64,
}

struct BudgetInner {
    max_items: usize,
    max_serialized_bytes: usize,
    state: Mutex<BudgetState>,
    failed_tx: watch::Sender<Option<LiveStreamBufferError>>,
    closed_tx: watch::Sender<bool>,
}

#[derive(Clone)]
pub struct LiveStreamBudget {
    inner: Arc<BudgetInner>,
}

pub fn make_live_stream_budget(limits: Option<LiveStreamLimits>) -> LiveStreamBudget {
    let limits = match limits {
        Some(limits) => limits,
        None => LiveStreamLimits {
            max_items: None,
            max_serialized_bytes: None,
        },
    };
    let (failed_tx, _) = watch::channel(None);
    let (closed_tx, _) = watch::channel(false);
    LiveStreamBudget {
        inner: Arc::new(BudgetInner {
            max_items: limits.max_items.unwrap_or(LIVE_STREAM_MAX_ITEMS),
            max_serialized_bytes: limits
                .max_serialized_bytes
                .unwrap_or(LIVE_STREAM_MAX_SERIALIZED_BYTES),
            state: Mutex::new(BudgetState {
                failure: None,
                retained: HashMap::new(),
                retained_serialized_bytes: 0,
                next_id: 0,
            }),
            failed_tx,
            closed_tx,
        }),
    }
}

async fn wait_for_failure(budget: &LiveStreamBudget) -> LiveStreamBufferError {
    let mut receiver = budget.inner.failed_tx.subscribe();
    loop {
        if let Some(error) = budget.failure() {
            return error;
        }
        if receiver.changed().await.is_err() {
            return budget.failure().unwrap_or_else(buffer_full_error);
        }
    }
}

impl LiveStreamBudget {
    fn failure(&self) -> Option<LiveStreamBufferError> {
        lock(&self.inner.state).failure.clone()
    }

    pub fn check(&self) -> Result<(), LiveStreamBufferError> {
        match self.failure() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub async fn failed(&self) -> LiveStreamBufferError {
        wait_for_failure(self).await
    }

    pub async fn closed(&self) {
        let mut receiver = self.inner.closed_tx.subscribe();
        loop {
            if *receiver.borrow() {
                return;
            }
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }

    fn mark_closed(&self) {
        self.inner.closed_tx.send_replace(true);
    }

    pub fn usage(&self) -> (usize, usize) {
        let state = lock(&self.inner.state);
        (state.retained.len(), state.retained_serialized_bytes)
    }

    fn mark_overflow_locked(state: &mut BudgetState) -> LiveStreamBufferError {
        match &state.failure {
            Some(error) => error.clone(),
            None => {
                let error = buffer_full_error();
                state.failure = Some(error.clone());
                error
            }
        }
    }

    fn notify_overflow(
        &self,
        error: LiveStreamBufferError,
        retained_items: usize,
        retained_serialized_bytes: usize,
        next_items: usize,
        next_serialized_bytes: usize,
    ) {
        self.inner.failed_tx.send_replace(Some(error));
        tracing::warn!(
            retained_items,
            retained_serialized_bytes,
            next_items,
            next_serialized_bytes,
            max_items = self.inner.max_items,
            max_serialized_bytes = self.inner.max_serialized_bytes,
            "orchestration live event buffer is full"
        );
    }

    pub fn retain<A: Serialize>(
        &self,
        value: A,
    ) -> Result<RetainedLiveItem<A>, LiveStreamBufferError> {
        let serialized_bytes = serialized_size(&value);
        let mut state = lock(&self.inner.state);
        if let Some(error) = &state.failure {
            return Err(error.clone());
        }
        let next_items = state.retained.len() + 1;
        let next_serialized_bytes = state
            .retained_serialized_bytes
            .saturating_add(serialized_bytes);
        if next_items > self.inner.max_items
            || next_serialized_bytes > self.inner.max_serialized_bytes
        {
            let retained_items = state.retained.len();
            let retained_serialized_bytes = state.retained_serialized_bytes;
            let error = Self::mark_overflow_locked(&mut state);
            drop(state);
            self.notify_overflow(
                error.clone(),
                retained_items,
                retained_serialized_bytes,
                next_items,
                next_serialized_bytes,
            );
            return Err(error);
        }
        let id = state.next_id;
        state.next_id += 1;
        state.retained.insert(id, serialized_bytes);
        state.retained_serialized_bytes = next_serialized_bytes;
        Ok(RetainedLiveItem {
            value,
            serialized_bytes,
            id,
        })
    }

    pub fn replace<A: Serialize>(
        &self,
        previous: &[RetainedLiveItem<A>],
        values: Vec<A>,
    ) -> Result<Vec<RetainedLiveItem<A>>, LiveStreamBufferError> {
        let serialized: Vec<usize> = values.iter().map(serialized_size).collect();
        let mut state = lock(&self.inner.state);
        if let Some(error) = &state.failure {
            return Err(error.clone());
        }
        let mut next_items = state.retained.len() + values.len();
        let mut next_serialized_bytes = state.retained_serialized_bytes;
        for bytes in &serialized {
            next_serialized_bytes = next_serialized_bytes.saturating_add(*bytes);
        }
        for item in previous {
            if state.retained.contains_key(&item.id) {
                next_items -= 1;
                next_serialized_bytes = next_serialized_bytes.saturating_sub(item.serialized_bytes);
            }
        }
        if next_items > self.inner.max_items
            || next_serialized_bytes > self.inner.max_serialized_bytes
        {
            let retained_items = state.retained.len();
            let retained_serialized_bytes = state.retained_serialized_bytes;
            let error = Self::mark_overflow_locked(&mut state);
            drop(state);
            self.notify_overflow(
                error.clone(),
                retained_items,
                retained_serialized_bytes,
                next_items,
                next_serialized_bytes,
            );
            return Err(error);
        }
        for item in previous {
            if let Some(bytes) = state.retained.remove(&item.id) {
                state.retained_serialized_bytes =
                    state.retained_serialized_bytes.saturating_sub(bytes);
            }
        }
        let mut items = Vec::with_capacity(values.len());
        for (value, serialized_bytes) in values.into_iter().zip(serialized) {
            let id = state.next_id;
            state.next_id += 1;
            state.retained.insert(id, serialized_bytes);
            items.push(RetainedLiveItem {
                value,
                serialized_bytes,
                id,
            });
        }
        state.retained_serialized_bytes = next_serialized_bytes;
        Ok(items)
    }

    pub fn release<A>(&self, items: &[RetainedLiveItem<A>]) {
        let mut state = lock(&self.inner.state);
        for item in items {
            if state.retained.remove(&item.id).is_some() {
                state.retained_serialized_bytes = state
                    .retained_serialized_bytes
                    .saturating_sub(item.serialized_bytes);
            }
        }
    }

    fn release_handles(&self, handles: &[(u64, usize)]) {
        let mut state = lock(&self.inner.state);
        for (id, serialized_bytes) in handles {
            if state.retained.remove(id).is_some() {
                state.retained_serialized_bytes = state
                    .retained_serialized_bytes
                    .saturating_sub(*serialized_bytes);
            }
        }
    }

    fn release_all_except(&self, keep: &HashSet<u64>) {
        let mut state = lock(&self.inner.state);
        let ids: Vec<u64> = state
            .retained
            .keys()
            .filter(|id| !keep.contains(id))
            .copied()
            .collect();
        for id in ids {
            if let Some(bytes) = state.retained.remove(&id) {
                state.retained_serialized_bytes =
                    state.retained_serialized_bytes.saturating_sub(bytes);
            }
        }
    }
}

type DeliveryResponse<A> = oneshot::Sender<Result<Option<Vec<A>>, LiveStreamBufferError>>;
type DeliveryPending<A> =
    Option<Pin<Box<dyn Future<Output = Option<Result<Vec<A>, LiveStreamBufferError>>> + Send>>>;
type RetainPending<A> = Option<Pin<Box<dyn Future<Output = Option<RetainedLiveItem<A>>> + Send>>>;
type ReplayFactory<A> = Box<dyn Fn(f64) -> Pin<Box<dyn Stream<Item = A> + Send>> + Send + Sync>;
type EventFilter<A> = Box<dyn Fn(&A) -> bool + Send + Sync>;
type SharedEventFilter<A> = Arc<dyn Fn(&A) -> bool + Send + Sync>;

struct DeliverShared {
    budget: LiveStreamBudget,
    in_flight: Mutex<Vec<(u64, usize)>>,
}

impl DeliverShared {
    fn release_in_flight(&self) {
        let handles = {
            let mut in_flight = lock(&self.in_flight);
            std::mem::take(&mut *in_flight)
        };
        self.budget.release_handles(&handles);
    }

    fn cleanup_failure(&self) {
        let keep: HashSet<u64> = lock(&self.in_flight).iter().map(|(id, _)| *id).collect();
        self.budget.release_all_except(&keep);
        self.budget.mark_closed();
    }
}

struct DeliverStream<A> {
    shared: Arc<DeliverShared>,
    request_tx: mpsc::Sender<DeliveryResponse<A>>,
    task: Option<JoinHandle<()>>,
    pending: DeliveryPending<A>,
    finished: bool,
}

impl<A> Drop for DeliverStream<A> {
    fn drop(&mut self) {
        self.shared.release_in_flight();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl<A: Send + 'static> Stream for DeliverStream<A> {
    type Item = Result<Vec<A>, LiveStreamBufferError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(pending) = this.pending.as_mut() {
                match pending.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(result) => {
                        this.pending = None;
                        if result.as_ref().is_some_and(|item| item.is_err()) || result.is_none() {
                            this.finished = true;
                        }
                        return Poll::Ready(result);
                    }
                }
            }
            if this.finished {
                return Poll::Ready(None);
            }
            let shared = this.shared.clone();
            let request_tx = this.request_tx.clone();
            this.pending = Some(Box::pin(async move {
                let shared = shared;
                shared.release_in_flight();
                if let Some(error) = shared.budget.failure() {
                    return Some(Err(error));
                }
                let (responder, response) = oneshot::channel();
                if request_tx.send(responder).await.is_err() {
                    return shared.budget.failure().map(Err);
                }
                match response.await {
                    Ok(Ok(Some(values))) => Some(Ok(values)),
                    Ok(Ok(None)) => None,
                    Ok(Err(error)) => Some(Err(error)),
                    Err(_) => shared.budget.failure().map(Err),
                }
            }));
        }
    }
}

async fn run_deliver_source<A: Send + 'static>(
    mut source: Pin<Box<dyn Stream<Item = Vec<RetainedLiveItem<A>>> + Send>>,
    shared: Arc<DeliverShared>,
    mut request_rx: mpsc::Receiver<DeliveryResponse<A>>,
) {
    let mut failed = false;
    loop {
        tokio::select! {
            biased;
            _error = wait_for_failure(&shared.budget) => {
                failed = true;
                break;
            }
            request = request_rx.recv() => {
                let Some(responder) = request else { break; };
                let outcome: Result<Option<Vec<RetainedLiveItem<A>>>, LiveStreamBufferError> = tokio::select! {
                    biased;
                    error = wait_for_failure(&shared.budget) => Err(error),
                    item = source.next() => Ok(item),
                };
                match outcome {
                    Ok(Some(items)) => {
                        {
                            let mut in_flight = lock(&shared.in_flight);
                            in_flight.clear();
                            in_flight.extend(items.iter().map(|item| (item.id, item.serialized_bytes)));
                        }
                        if let Some(error) = shared.budget.failure() {
                            let _ = responder.send(Err(error));
                            failed = true;
                            break;
                        }
                        let values = items.into_iter().map(|item| item.value).collect();
                        if responder.send(Ok(Some(values))).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {
                        let _ = responder.send(Ok(None));
                        break;
                    }
                    Err(error) => {
                        let _ = responder.send(Err(error));
                        failed = true;
                        break;
                    }
                }
            }
        }
    }
    if failed {
        drop(source);
        shared.cleanup_failure();
    }
}

impl LiveStreamBudget {
    pub fn deliver<A, S>(
        &self,
        stream: S,
    ) -> impl Stream<Item = Result<Vec<A>, LiveStreamBufferError>> + use<A, S>
    where
        A: Send + 'static,
        S: Stream<Item = Vec<RetainedLiveItem<A>>> + Send + 'static,
    {
        let shared = Arc::new(DeliverShared {
            budget: self.clone(),
            in_flight: Mutex::new(Vec::new()),
        });
        let (request_tx, request_rx) = mpsc::channel(1);
        let source: Pin<Box<dyn Stream<Item = Vec<RetainedLiveItem<A>>> + Send>> = Box::pin(stream);
        let task = tokio::spawn(run_deliver_source(source, shared.clone(), request_rx));
        DeliverStream {
            shared,
            request_tx,
            task: Some(task),
            pending: None,
            finished: false,
        }
    }
}

struct ManagedStream<S> {
    inner: Pin<Box<S>>,
    tasks: Vec<JoinHandle<()>>,
}

impl<S: Stream> Stream for ManagedStream<S> {
    type Item = S::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().inner.as_mut().poll_next(cx)
    }
}

impl<S> Drop for ManagedStream<S> {
    fn drop(&mut self) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

struct RetainQueueState<A> {
    items: VecDeque<RetainedLiveItem<A>>,
    finished: bool,
}

struct RetainShared<A> {
    budget: LiveStreamBudget,
    queue: Mutex<RetainQueueState<A>>,
    notify: Notify,
}

struct RetainLiveStream<A> {
    shared: Arc<RetainShared<A>>,
    task: Option<JoinHandle<()>>,
    pending: RetainPending<A>,
}

impl<A> Drop for RetainLiveStream<A> {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let items: Vec<RetainedLiveItem<A>> = {
            let mut queue = lock(&self.shared.queue);
            queue.finished = true;
            queue.items.drain(..).collect()
        };
        self.shared.budget.release(&items);
    }
}

impl<A: Send + 'static> Stream for RetainLiveStream<A> {
    type Item = RetainedLiveItem<A>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(pending) = this.pending.as_mut() {
                match pending.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(result) => {
                        this.pending = None;
                        if result.is_none() {
                            return Poll::Ready(None);
                        }
                        return Poll::Ready(result);
                    }
                }
            }
            let shared = this.shared.clone();
            this.pending = Some(Box::pin(async move {
                loop {
                    let notified = shared.notify.notified();
                    {
                        let mut queue = lock(&shared.queue);
                        if let Some(item) = queue.items.pop_front() {
                            return Some(item);
                        }
                        if queue.finished {
                            return None;
                        }
                    }
                    notified.await;
                }
            }));
        }
    }
}

fn shutdown_retain<A>(shared: &RetainShared<A>) {
    let items: Vec<RetainedLiveItem<A>> = {
        let mut queue = lock(&shared.queue);
        queue.finished = true;
        queue.items.drain(..).collect()
    };
    shared.budget.release(&items);
    shared.notify.notify_one();
}

async fn run_retain_source<A, S>(mut source: Pin<Box<S>>, shared: Arc<RetainShared<A>>)
where
    A: Serialize + Send + 'static,
    S: Stream<Item = A> + Send + ?Sized,
{
    loop {
        tokio::select! {
            biased;
            _error = wait_for_failure(&shared.budget) => {
                shutdown_retain(&shared);
                break;
            }
            maybe_value = source.next() => match maybe_value {
                Some(value) => match shared.budget.retain(value) {
                    Ok(item) => {
                        let mut queue = lock(&shared.queue);
                        if queue.finished {
                            drop(queue);
                            shared.budget.release(&[item]);
                            break;
                        }
                        queue.items.push_back(item);
                        drop(queue);
                        shared.notify.notify_one();
                    }
                    Err(_) => {
                        shutdown_retain(&shared);
                        break;
                    }
                },
                None => {
                    {
                        let mut queue = lock(&shared.queue);
                        queue.finished = true;
                    }
                    shared.notify.notify_one();
                    break;
                }
            },
        }
    }
}

pub fn retain_live_stream<A, S>(
    source: S,
    budget: &LiveStreamBudget,
) -> impl Stream<Item = RetainedLiveItem<A>>
where
    A: Serialize + Send + 'static,
    S: Stream<Item = A> + Send + 'static,
{
    let shared = Arc::new(RetainShared {
        budget: budget.clone(),
        queue: Mutex::new(RetainQueueState {
            items: VecDeque::new(),
            finished: false,
        }),
        notify: Notify::new(),
    });
    let source: Pin<Box<dyn Stream<Item = A> + Send>> = Box::pin(source);
    let task = tokio::spawn(run_retain_source(source, shared.clone()));
    RetainLiveStream {
        shared,
        task: Some(task),
        pending: None,
    }
}

struct LatestMeta {
    finished: bool,
    closed: bool,
}

struct LatestState<A> {
    budget: LiveStreamBudget,
    pending: Mutex<HashMap<String, RetainedLiveItem<A>>>,
    meta: Mutex<LatestMeta>,
    ready: Notify,
}

async fn run_latest_source<A, S, F>(mut source: Pin<Box<S>>, key: F, state: Arc<LatestState<A>>)
where
    A: Serialize + Send + 'static,
    S: Stream<Item = A> + Send + ?Sized,
    F: Fn(&A) -> String + Send,
{
    loop {
        let value = tokio::select! {
            biased;
            _error = wait_for_failure(&state.budget) => break,
            value = source.next() => match value {
                Some(value) => value,
                None => break,
            },
        };
        if state.budget.failure().is_some() {
            break;
        }
        let identity = key(&value);
        let mut pending = lock(&state.pending);
        if pending
            .get(&identity)
            .is_some_and(|previous| sequence_of(&previous.value) >= sequence_of(&value))
        {
            continue;
        }
        let previous = pending.remove(&identity);
        let was_empty = pending.is_empty();
        let previous_slice: Vec<RetainedLiveItem<A>> = previous.into_iter().collect();
        match state.budget.replace(&previous_slice, vec![value]) {
            Ok(mut items) => {
                if let Some(item) = items.pop() {
                    pending.insert(identity, item);
                    drop(pending);
                    if was_empty {
                        state.ready.notify_one();
                    }
                } else {
                    drop(pending);
                }
            }
            Err(_) => {
                drop(pending);
                break;
            }
        }
    }
    {
        let mut meta = lock(&state.meta);
        meta.finished = true;
    }
    state.ready.notify_one();
}

async fn latest_failure_cleanup<A>(state: Arc<LatestState<A>>) {
    let _error = wait_for_failure(&state.budget).await;
    let released: Vec<RetainedLiveItem<A>> = {
        let mut pending = lock(&state.pending);
        let items = pending.drain().map(|(_, item)| item).collect();
        let mut meta = lock(&state.meta);
        meta.closed = true;
        items
    };
    state.budget.release(&released);
    state.ready.notify_one();
}

pub fn buffer_latest_live_stream<A, S, F>(
    source: S,
    key: F,
    limits: Option<LiveStreamLimits>,
) -> impl Stream<Item = Result<Vec<A>, LiveStreamBufferError>>
where
    A: Serialize + Send + 'static,
    S: Stream<Item = A> + Send + 'static,
    F: Fn(&A) -> String + Send + 'static,
{
    let budget = make_live_stream_budget(limits);
    let state = Arc::new(LatestState {
        budget: budget.clone(),
        pending: Mutex::new(HashMap::new()),
        meta: Mutex::new(LatestMeta {
            finished: false,
            closed: false,
        }),
        ready: Notify::new(),
    });
    let source: Pin<Box<dyn Stream<Item = A> + Send>> = Box::pin(source);
    let ingest_task = tokio::spawn(run_latest_source(source, key, state.clone()));
    let cleanup_state = state.clone();
    let cleanup_task = tokio::spawn(latest_failure_cleanup(cleanup_state));

    let ready_stream = futures::stream::unfold(state, |state| async move {
        loop {
            let batch = {
                let mut pending = lock(&state.pending);
                if pending.is_empty() {
                    None
                } else {
                    let mut items: Vec<RetainedLiveItem<A>> =
                        pending.drain().map(|(_, item)| item).collect();
                    items.sort_by(|left, right| {
                        sequence_of(&left.value)
                            .partial_cmp(&sequence_of(&right.value))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    Some(items)
                }
            };
            if let Some(batch) = batch {
                return Some((batch, state));
            }
            let finished = {
                let meta = lock(&state.meta);
                meta.finished || meta.closed
            };
            if finished {
                return None;
            }
            state.ready.notified().await;
        }
    });

    let delivery = budget.deliver(ready_stream);
    ManagedStream {
        inner: Box::pin(delivery),
        tasks: vec![ingest_task, cleanup_task],
    }
}

pub struct ReplayLiveInput<A, B> {
    pub subscribe: Box<dyn FnOnce() -> Pin<Box<dyn Stream<Item = A> + Send>> + Send>,
    pub latest_sequence: Pin<Box<dyn Future<Output = f64> + Send>>,
    pub replay: ReplayFactory<A>,
    pub after_sequence: Option<f64>,
    pub filter: Option<EventFilter<A>>,
    pub project: Box<dyn Fn(A) -> B + Send + Sync>,
}

type BoxedProjectedStream<B> =
    Pin<Box<dyn Stream<Item = Result<Vec<B>, LiveStreamBufferError>> + Send>>;

pub fn replay_and_buffer_projected_live_events<A, B>(
    input: ReplayLiveInput<A, B>,
    limits: Option<LiveStreamLimits>,
) -> impl Stream<Item = Result<Vec<B>, LiveStreamBufferError>>
where
    A: Send + 'static,
    B: Serialize + Send + 'static,
{
    let ReplayLiveInput {
        subscribe,
        latest_sequence,
        replay,
        after_sequence,
        filter,
        project,
    } = input;
    let filter: Option<SharedEventFilter<A>> = filter.map(Arc::from);
    let project: Arc<dyn Fn(A) -> B + Send + Sync> = Arc::from(project);

    let initialize = async move {
        let budget = make_live_stream_budget(limits);
        let subscription = subscribe();
        let (live_tx, live_rx) = mpsc::unbounded_channel::<RetainedLiveItem<B>>();
        let live_filter = filter.clone();
        let live_project = project.clone();
        let live_budget = budget.clone();
        let live_task = tokio::spawn(async move {
            let mut subscription = subscription;
            loop {
                tokio::select! {
                    biased;
                    _error = wait_for_failure(&live_budget) => {
                        break;
                    }
                    event = subscription.next() => {
                        let Some(event) = event else { break; };
                        if let Some(filter) = &live_filter
                            && !filter(&event)
                        {
                            continue;
                        }
                        let projected = (live_project)(event);
                        match live_budget.retain(projected) {
                            Ok(item) => {
                                if live_tx.send(item).is_err() {
                                    break;
                                }
                            }
                            Err(_) => {
                                break;
                            }
                        }
                    }
                }
            }
            drop(subscription);
        });

        let init_future = async move {
            let high_water = latest_sequence.await;
            let through_sequence = high_water.max(after_sequence.unwrap_or(0.0));
            (high_water, through_sequence)
        };
        let mut init_future = Box::pin(init_future);
        let init_result = tokio::select! {
            biased;
            error = wait_for_failure(&budget) => Err(error),
            result = &mut init_future => Ok(result),
        };
        let (high_water, through_sequence) = match init_result {
            Ok(result) => result,
            Err(error) => {
                live_task.abort();
                drop(init_future);
                budget.release_all_except(&HashSet::new());
                budget.mark_closed();
                let error_stream: BoxedProjectedStream<B> =
                    Box::pin(futures::stream::once(async move { Err(error) }));
                return error_stream;
            }
        };

        let replay_events = replay(high_water);
        let replay_filter = filter.clone();
        let replay_project = project.clone();
        let replay_budget = budget.clone();
        let replay_retained = replay_events.filter_map(move |event| {
            let filter = replay_filter.clone();
            let project = replay_project.clone();
            let budget = replay_budget.clone();
            async move {
                if let Some(filter) = filter
                    && !filter(&event)
                {
                    return None;
                }
                let projected = project(event);
                match budget.retain(projected) {
                    Ok(item) => Some(vec![item]),
                    Err(_) => None,
                }
            }
        });
        let live_stream = futures::stream::unfold(live_rx, |mut receiver| async move {
            receiver.recv().await.map(|item| (vec![item], receiver))
        });
        let live_budget = budget.clone();
        let live_filtered = live_stream.filter_map(move |batch| {
            let budget = live_budget.clone();
            async move {
                let mut kept = Vec::new();
                for item in batch {
                    if sequence_of(&item.value) > through_sequence {
                        kept.push(item);
                    } else {
                        budget.release(&[item]);
                    }
                }
                if kept.is_empty() { None } else { Some(kept) }
            }
        });
        let source = replay_retained.chain(live_filtered);
        let delivery = budget.deliver(source);
        let managed = ManagedStream {
            inner: Box::pin(delivery),
            tasks: vec![live_task],
        };
        let boxed: BoxedProjectedStream<B> = Box::pin(managed);
        boxed
    };

    futures::stream::once(initialize).flatten()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::marker::PhantomData;

    use futures::stream;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::sync::{oneshot, watch};

    use super::*;

    type BoxedSendStream<T> = Pin<Box<dyn Stream<Item = T> + Send>>;

    async fn wait_true(mut receiver: watch::Receiver<bool>) {
        let _ = receiver.wait_for(|value| *value).await;
    }

    struct DropSignalStream<S> {
        inner: Pin<Box<S>>,
        closed: Option<watch::Sender<bool>>,
    }

    impl<S: Stream> Stream for DropSignalStream<S> {
        type Item = S::Item;

        fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            self.get_mut().inner.as_mut().poll_next(cx)
        }
    }

    impl<S> Drop for DropSignalStream<S> {
        fn drop(&mut self) {
            if let Some(closed) = self.closed.take() {
                closed.send_replace(true);
            }
        }
    }

    fn signal_on_drop<S>(stream: S) -> (BoxedSendStream<S::Item>, watch::Receiver<bool>)
    where
        S: Stream + Send + 'static,
        S::Item: Send + 'static,
    {
        let (closed, receiver) = watch::channel(false);
        let wrapped = DropSignalStream {
            inner: Box::pin(stream),
            closed: Some(closed),
        };
        (Box::pin(wrapped), receiver)
    }

    #[tokio::test]
    async fn closes_source_without_releasing_batch_still_waiting_for_ack() {
        let budget = make_live_stream_budget(Some(LiveStreamLimits {
            max_items: Some(3),
            max_serialized_bytes: None,
        }));
        let first = budget.retain(json!({"text": "first"})).unwrap();
        let second = budget.retain(json!({"text": "second"})).unwrap();
        let third = budget.retain(json!({"text": "third"})).unwrap();
        let source_inner = stream::iter(vec![
            vec![first.clone()],
            vec![second.clone()],
            vec![third.clone()],
        ]);
        let (source, closed) = signal_on_drop(source_inner);
        let mut deliveries = Box::pin(budget.deliver(source));
        assert_eq!(
            deliveries.next().await.unwrap().unwrap(),
            vec![json!({"text": "first"})]
        );
        assert_eq!(budget.usage().0, 3);
        let overflow = budget.retain(json!({"text": "fourth"}));
        assert!(overflow.is_err());
        wait_true(closed).await;
        budget.closed().await;
        assert_eq!(budget.usage().0, 1);
        drop(deliveries);
        assert_eq!(budget.usage(), (0, 0));
    }

    async fn buffer_latest_overflow(by_items: bool) {
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let first = json!({"sequence": 1, "text": "é".repeat(20)});
        let next = json!({"sequence": 2, "text": "é".repeat(20)});
        let first_for_source = first.clone();
        let next_for_source = next.clone();
        let source_inner =
            stream::once(async move { first_for_source }).chain(stream::once(async move {
                let _ = release_rx.await;
                next_for_source
            }));
        let (source, closed) = signal_on_drop(source_inner);
        let limits = if by_items {
            LiveStreamLimits {
                max_items: Some(1),
                max_serialized_bytes: None,
            }
        } else {
            LiveStreamLimits {
                max_items: None,
                max_serialized_bytes: Some(serialized_size(&first)),
            }
        };
        let mut buffered = Box::pin(buffer_latest_live_stream(
            source,
            |_value: &Value| "same-thread".to_owned(),
            Some(limits),
        ));
        assert_eq!(buffered.next().await.unwrap().unwrap(), vec![first]);
        let _ = release_tx.send(());
        wait_true(closed).await;
        let result = buffered.next().await;
        assert!(matches!(result, Some(Err(_))));
    }

    #[tokio::test]
    async fn buffer_latest_counts_unacknowledged_state_against_items_limit() {
        buffer_latest_overflow(true).await;
    }

    #[tokio::test]
    async fn buffer_latest_counts_unacknowledged_state_against_bytes_limit() {
        buffer_latest_overflow(false).await;
    }

    #[derive(Clone, Debug, PartialEq, serde::Serialize)]
    struct Event {
        sequence: u64,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
    }

    fn event(sequence: u64, text: &str) -> Event {
        Event {
            sequence,
            text: text.to_owned(),
            thread_id: None,
        }
    }

    fn selected_event(sequence: u64, text: &str, thread_id: &str) -> Event {
        Event {
            sequence,
            text: text.to_owned(),
            thread_id: Some(thread_id.to_owned()),
        }
    }

    struct PubSubInner<A> {
        next_id: u64,
        subscribers: HashMap<u64, (VecDeque<A>, Arc<Notify>)>,
    }

    #[derive(Clone)]
    struct TestPubSub<A> {
        inner: Arc<Mutex<PubSubInner<A>>>,
    }

    impl<A: Clone> TestPubSub<A> {
        fn new() -> Self {
            TestPubSub {
                inner: Arc::new(Mutex::new(PubSubInner {
                    next_id: 0,
                    subscribers: HashMap::new(),
                })),
            }
        }

        fn publish(&self, event: A) {
            let mut inner = lock(&self.inner);
            for (queue, notify) in inner.subscribers.values_mut() {
                queue.push_back(event.clone());
                notify.notify_one();
            }
        }

        fn publish_all(&self, events: impl IntoIterator<Item = A>) {
            for event in events {
                self.publish(event);
            }
        }

        fn size(&self) -> usize {
            let inner = lock(&self.inner);
            inner
                .subscribers
                .values()
                .map(|(queue, _)| queue.len())
                .sum()
        }

        fn subscribe(&self) -> (Pin<Box<dyn Stream<Item = A> + Send>>, watch::Receiver<bool>)
        where
            A: Send + 'static,
        {
            let (closed, closed_receiver) = watch::channel(false);
            let notify = Arc::new(Notify::new());
            let id = {
                let mut inner = lock(&self.inner);
                let id = inner.next_id;
                inner.next_id += 1;
                inner
                    .subscribers
                    .insert(id, (VecDeque::new(), notify.clone()));
                id
            };
            let handle = SubHandle {
                id,
                pubsub: self.inner.clone(),
                notify,
                closed,
            };
            let stream = futures::stream::unfold(handle, |handle| async move {
                loop {
                    let value = {
                        let mut inner = lock(&handle.pubsub);
                        inner
                            .subscribers
                            .get_mut(&handle.id)
                            .and_then(|(queue, _)| queue.pop_front())
                    };
                    if let Some(value) = value {
                        return Some((value, handle));
                    }
                    handle.notify.notified().await;
                }
            });
            (Box::pin(stream), closed_receiver)
        }
    }

    struct SubHandle<A> {
        id: u64,
        pubsub: Arc<Mutex<PubSubInner<A>>>,
        notify: Arc<Notify>,
        closed: watch::Sender<bool>,
    }

    impl<A> Drop for SubHandle<A> {
        fn drop(&mut self) {
            let mut inner = lock(&self.pubsub);
            inner.subscribers.remove(&self.id);
            drop(inner);
            self.closed.send_replace(true);
        }
    }

    async fn replay_overflow(by_items: bool) {
        let pubsub = TestPubSub::<Event>::new();
        let events = vec![event(1, "one"), event(2, "two"), event(3, "three")];
        let limits = if by_items {
            LiveStreamLimits {
                max_items: Some(1),
                max_serialized_bytes: None,
            }
        } else {
            LiveStreamLimits {
                max_items: None,
                max_serialized_bytes: Some(40),
            }
        };
        let (shutdown_tx, mut shutdown_rx) = mpsc::unbounded_channel();
        let pubsub_for_subscribe = pubsub.clone();
        let first_event = events[0].clone();
        let input = ReplayLiveInput {
            subscribe: Box::new(move || {
                let (stream, receiver) = pubsub_for_subscribe.subscribe();
                let _ = shutdown_tx.send(receiver);
                stream
            }),
            latest_sequence: Box::pin(async { 1.0 }),
            replay: Box::new(move |_through| Box::pin(stream::iter(vec![first_event.clone()]))),
            after_sequence: None,
            filter: None,
            project: Box::new(|event: Event| event),
        };
        let mut stream = Box::pin(replay_and_buffer_projected_live_events(
            input,
            Some(limits.clone()),
        ));
        let first_batch = stream.next().await.unwrap().unwrap();
        assert_eq!(first_batch, vec![events[0].clone()]);
        let received = first_batch;
        pubsub.publish_all(events[1..].iter().cloned());
        let shutdown = shutdown_rx.recv().await.unwrap();
        wait_true(shutdown).await;
        let overflow = stream.next().await;
        assert!(matches!(overflow, Some(Err(_))));
        drop(stream);

        let through_events = events.clone();
        let resumed_pubsub = pubsub.clone();
        let resumed_input = ReplayLiveInput {
            subscribe: Box::new(move || {
                let (stream, _receiver) = resumed_pubsub.subscribe();
                stream
            }),
            after_sequence: Some(1.0),
            latest_sequence: Box::pin(async { 3.0 }),
            replay: Box::new(move |through| {
                let matches: Vec<Event> = through_events
                    .iter()
                    .filter(|event| event.sequence > 1 && (event.sequence as f64) <= through)
                    .cloned()
                    .collect();
                Box::pin(stream::iter(matches))
            }),
            filter: None,
            project: Box::new(|event: Event| event),
        };
        let resumed_results: Vec<_> =
            replay_and_buffer_projected_live_events(resumed_input, Some(limits))
                .take(2)
                .collect()
                .await;
        let mut resumed = Vec::new();
        for result in resumed_results {
            resumed.extend(result.expect("resumed batch"));
        }
        assert_eq!(resumed, vec![events[1].clone(), events[2].clone()]);
        let mut combined = received;
        combined.extend(resumed);
        assert_eq!(combined, events);
        assert_eq!(pubsub.size(), 0);
    }

    #[tokio::test]
    async fn replay_replays_undelivered_tail_after_items_overflow() {
        replay_overflow(true).await;
    }

    #[tokio::test]
    async fn replay_replays_undelivered_tail_after_bytes_overflow() {
        replay_overflow(false).await;
    }

    struct BlockedRead<A> {
        started: watch::Sender<bool>,
        started_signaled: bool,
        closed: Option<watch::Sender<bool>>,
        _marker: PhantomData<fn() -> A>,
    }

    impl<A> Unpin for BlockedRead<A> {}

    impl<A> BlockedRead<A> {
        fn new(started: watch::Sender<bool>, closed: watch::Sender<bool>) -> Self {
            BlockedRead {
                started,
                started_signaled: false,
                closed: Some(closed),
                _marker: PhantomData,
            }
        }
    }

    impl<A> Future for BlockedRead<A> {
        type Output = A;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<A> {
            let this = self.get_mut();
            if !this.started_signaled {
                this.started_signaled = true;
                this.started.send_replace(true);
            }
            Poll::Pending
        }
    }

    impl<A> Drop for BlockedRead<A> {
        fn drop(&mut self) {
            if let Some(closed) = self.closed.take() {
                closed.send_replace(true);
            }
        }
    }

    async fn blocked_cancel(high_water_phase: bool) {
        let pubsub = TestPubSub::<Event>::new();
        let (started_tx, started_rx) = watch::channel(false);
        let (closed_tx, closed_rx) = watch::channel(false);
        let (shutdown_tx, mut shutdown_rx) = mpsc::unbounded_channel();
        let pubsub_for_subscribe = pubsub.clone();
        let subscribe = Box::new(move || {
            let (stream, receiver) = pubsub_for_subscribe.subscribe();
            let _ = shutdown_tx.send(receiver);
            stream
        });
        let input = if high_water_phase {
            ReplayLiveInput {
                subscribe,
                latest_sequence: Box::pin(BlockedRead::<f64>::new(started_tx, closed_tx)),
                replay: Box::new(|_through| Box::pin(stream::empty())),
                after_sequence: None,
                filter: None,
                project: Box::new(|event: Event| event),
            }
        } else {
            ReplayLiveInput {
                subscribe,
                latest_sequence: Box::pin(async { 0.0 }),
                replay: Box::new(move |_through| {
                    Box::pin(stream::once(BlockedRead::<Event>::new(
                        started_tx.clone(),
                        closed_tx.clone(),
                    )))
                }),
                after_sequence: None,
                filter: None,
                project: Box::new(|event: Event| event),
            }
        };
        let stream = replay_and_buffer_projected_live_events(
            input,
            Some(LiveStreamLimits {
                max_items: Some(2),
                max_serialized_bytes: None,
            }),
        );
        let reader = tokio::spawn(async move {
            let mut stream = Box::pin(stream);
            stream.next().await
        });
        wait_true(started_rx).await;
        pubsub.publish_all(vec![event(1, "one"), event(2, "two"), event(3, "overflow")]);
        let shutdown = shutdown_rx.recv().await.unwrap();
        wait_true(shutdown).await;
        wait_true(closed_rx).await;
        let result = reader.await.unwrap();
        assert!(matches!(result, Some(Err(_))));
        assert_eq!(pubsub.size(), 0);
        pubsub.publish(event(4, "after overflow"));
        assert_eq!(pubsub.size(), 0);
    }

    #[tokio::test]
    async fn replay_unsubscribes_and_cancels_blocked_high_water_read_on_live_overflow() {
        blocked_cancel(true).await;
    }

    #[tokio::test]
    async fn replay_unsubscribes_and_cancels_blocked_replay_read_on_live_overflow() {
        blocked_cancel(false).await;
    }

    #[tokio::test]
    async fn replay_lets_fast_reader_replay_page_larger_than_both_limits() {
        let pubsub = TestPubSub::<Event>::new();
        let events: Vec<Event> = (1..=20)
            .map(|sequence| event(sequence, "historical event"))
            .collect();
        let replay_events = events.clone();
        let pubsub_for_subscribe = pubsub.clone();
        let input = ReplayLiveInput {
            subscribe: Box::new(move || {
                let (stream, _receiver) = pubsub_for_subscribe.subscribe();
                stream
            }),
            latest_sequence: Box::pin(async { 20.0 }),
            replay: Box::new(move |_through| Box::pin(stream::iter(replay_events.clone()))),
            after_sequence: None,
            filter: None,
            project: Box::new(|event: Event| event),
        };
        let results: Vec<_> = replay_and_buffer_projected_live_events(
            input,
            Some(LiveStreamLimits {
                max_items: Some(2),
                max_serialized_bytes: Some(100),
            }),
        )
        .take(20)
        .collect()
        .await;
        let mut replayed = Vec::new();
        for result in results {
            replayed.extend(result.expect("replay batch"));
        }
        assert_eq!(replayed, events);
        assert_eq!(pubsub.size(), 0);
    }

    #[tokio::test]
    async fn replay_filters_unrelated_events_and_deduplicates_overlap() {
        let pubsub = TestPubSub::<Event>::new();
        let (high_water_started_tx, high_water_started_rx) = watch::channel(false);
        let (high_water_tx, high_water_rx) = oneshot::channel::<f64>();
        let first = selected_event(1, "first", "selected");
        let unrelated_replay = selected_event(0, "unrelated replay", "other");
        let overlap = selected_event(2, "overlap", "selected");
        let last = selected_event(10, "last", "selected");
        let replay_first = first.clone();
        let replay_overlap = overlap.clone();
        let pubsub_for_subscribe = pubsub.clone();
        let input = ReplayLiveInput {
            subscribe: Box::new(move || {
                let (stream, _receiver) = pubsub_for_subscribe.subscribe();
                stream
            }),
            latest_sequence: Box::pin(async move {
                high_water_started_tx.send_replace(true);
                let _ = high_water_rx.await;
                2.0
            }),
            replay: Box::new(move |_through| {
                Box::pin(stream::iter(vec![
                    unrelated_replay.clone(),
                    replay_first.clone(),
                    replay_overlap.clone(),
                ]))
            }),
            after_sequence: None,
            filter: Some(Box::new(|event: &Event| {
                event.thread_id.as_deref() == Some("selected")
            })),
            project: Box::new(|event: Event| event),
        };
        let stream = replay_and_buffer_projected_live_events(
            input,
            Some(LiveStreamLimits {
                max_items: Some(4),
                max_serialized_bytes: None,
            }),
        );
        let reader = tokio::spawn(async move {
            let results: Vec<_> = stream.take(3).collect().await;
            let mut events = Vec::new();
            for result in results {
                events.extend(result.expect("selected batch"));
            }
            events
        });
        wait_true(high_water_started_rx).await;
        let mut published = vec![overlap.clone()];
        for index in 0..6 {
            published.push(selected_event(index + 3, "unrelated", "other"));
        }
        published.push(last.clone());
        pubsub.publish_all(published);
        let _ = high_water_tx.send(2.0);
        let selected = reader.await.unwrap();
        assert_eq!(selected, vec![first, overlap, last]);
        assert_eq!(pubsub.size(), 0);
    }

    async fn concurrent_overflow(use_replace: bool) {
        let budget = make_live_stream_budget(Some(LiveStreamLimits {
            max_items: Some(1),
            max_serialized_bytes: None,
        }));
        let waiter_budget = budget.clone();
        let waiter = tokio::spawn(async move { waiter_budget.failed().await });
        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let budget_a = budget.clone();
        let budget_b = budget.clone();
        let barrier_a = barrier.clone();
        let barrier_b = barrier.clone();
        let task_a = tokio::spawn(async move {
            barrier_a.wait().await;
            if use_replace {
                budget_a
                    .replace(&[], vec![json!({"index": 0})])
                    .map(|items| items.len())
            } else {
                budget_a.retain(json!({"index": 0})).map(|_| 1)
            }
        });
        let task_b = tokio::spawn(async move {
            barrier_b.wait().await;
            if use_replace {
                budget_b
                    .replace(&[], vec![json!({"index": 1})])
                    .map(|items| items.len())
            } else {
                budget_b.retain(json!({"index": 1})).map(|_| 1)
            }
        });
        barrier.wait().await;
        let result_a = task_a.await.unwrap();
        let result_b = task_b.await.unwrap();
        let successes = [result_a.is_ok(), result_b.is_ok()]
            .into_iter()
            .filter(|ok| *ok)
            .count();
        let failures = [result_a.is_err(), result_b.is_err()]
            .into_iter()
            .filter(|err| *err)
            .count();
        assert_eq!((successes, failures), (1, 1));
        assert_eq!(budget.usage().0, 1);
        let check_error = budget
            .check()
            .expect_err("failure must be visible atomically");
        assert_eq!(check_error.message, LIVE_STREAM_BUFFER_FULL_MESSAGE);
        let failure = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
            .await
            .expect("waiter must be notified")
            .unwrap();
        assert_eq!(failure.message, LIVE_STREAM_BUFFER_FULL_MESSAGE);
    }

    #[tokio::test]
    async fn concurrent_retains_serialize_overflow_and_announce_failure_atomically() {
        concurrent_overflow(false).await;
    }

    #[tokio::test]
    async fn concurrent_replaces_serialize_overflow_and_announce_failure_atomically() {
        concurrent_overflow(true).await;
    }
}
