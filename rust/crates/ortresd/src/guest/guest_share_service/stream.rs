//! `GuestShareService.stream`: the thread as the owner's thread subscription sends it. A bounded
//! snapshot, then the same wire events, batched the same way. Only the share's own state is added.

use std::sync::Arc;

use futures::future::ready;
use futures::stream::{self, BoxStream};
use futures::{FutureExt, Stream, StreamExt};
use ortres_orchestration::event_sink::stream::StreamInput;
use ortres_orchestration::thread_live_event_coalescer::coalesce_thread_live_stream;
use ortres_orchestration::thread_stream::{
    BuildBoundedThreadStreamSnapshotInput, bounded_thread_stream_snapshot_from_wire,
};
use ortres_store::thread_event_wire::thread_stream_event_item;
use ortres_store::thread_projection_window::SnapshotWindowOptions;
use ortres_store::thread_projection_wire::project_thread_projection_for_wire_by_value;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::access::{TokenKind, is_shared_by};
use super::{GuestShareAccessError, GuestShareService};
use crate::guest_view::{guest_share_view, guest_thread_model};

const SNAPSHOT_ROW_LIMIT: u32 = 600;
const SNAPSHOT_USER_TURN_LIMIT: u32 = 20;

/// The encoded `GuestStreamEvent`s. Nothing is read or counted before the first poll.
pub type GuestStream = BoxStream<'static, Value>;

/// The thread record an event carries, for the share and the view.
fn thread_of(event: &Value) -> Option<&Value> {
    let carries_thread = matches!(
        event["type"].as_str(),
        Some(
            "thread.guest-share-updated"
                | "thread.metadata-updated"
                | "thread.model-selection-updated"
                | "thread.provider-switched"
        )
    );
    carries_thread.then(|| &event["payload"])
}

pub(super) fn ends_share(event: &Value, share_id: &str) -> bool {
    matches!(
        event["type"].as_str(),
        Some("thread.archived" | "thread.deleted")
    ) || thread_of(event).is_some_and(|thread| thread["guestShare"]["id"] != share_id)
}

/// A guest sees that a file changed, never the text of the change, whatever its status.
pub(super) fn without_file_text(item: &mut Value) {
    if item["type"] == "file_change"
        && let Some(item) = item.as_object_mut()
    {
        for key in ["diffStr", "oldStr", "newStr"] {
            item.shift_remove(key);
        }
    }
}

pub(super) fn rows_without_file_text(rows: Option<&mut Value>) {
    for row in rows.and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(item) = row.get_mut("item") {
            without_file_text(item);
        }
    }
}

/// The items of a snapshot's or a page's rows.
pub(super) fn row_items(rows: &Value) -> impl Iterator<Item = &Value> {
    rows.as_array()
        .into_iter()
        .flatten()
        .map(|row| &row["item"])
}

/// `Stream.takeUntil`: ends with the first item that `is_last`, without waiting for another.
fn take_through<S: Stream + Send + Unpin>(
    source: S,
    is_last: impl Fn(&S::Item) -> bool + Send,
) -> impl Stream<Item = S::Item> + Send
where
    S::Item: Send,
{
    stream::unfold(Some((source, is_last)), |state| async move {
        let (mut source, is_last) = state?;
        let item = source.next().await?;
        let state = (!is_last(&item)).then_some((source, is_last));
        Some((item, state))
    })
}

fn view_of(thread: &Value, providers: &[Value]) -> Option<Value> {
    let model = guest_thread_model(&thread["modelSelection"], providers);
    let view = guest_share_view(thread, &model);
    view.is_object().then_some(view)
}

fn view_event(view: Value) -> Value {
    json!({ "type": "view", "view": view })
}

fn thread_event(item: Value) -> Value {
    json!({ "type": "thread", "item": item })
}

fn ended() -> Value {
    json!({ "type": "ended" })
}

/// What a guest gets for an item of the owner's live stream.
fn guest_events(mut item: Value, share_id: &str, providers: &[Value]) -> Vec<Value> {
    if item["kind"] != "event" {
        return Vec::new();
    }
    if ends_share(&item["event"], share_id) {
        return vec![ended()];
    }
    let view = thread_of(&item["event"]).and_then(|thread| view_of(thread, providers));
    if item["event"]["type"] == "turn-item.updated" {
        without_file_text(&mut item["event"]["payload"]);
    }
    std::iter::once(thread_event(item))
        .chain(view.map(view_event))
        .collect()
}

impl GuestShareService {
    /// `stream`. It ends with `ended` once the share does. It ends without when Connect stops
    /// serving the link, the beta is turned off or a read fails: the browser reconnects, and
    /// `authorize` decides whether the link still works.
    pub async fn stream(&self, session: &str) -> Result<GuestStream, GuestShareAccessError> {
        let access = Arc::clone(&self.access);
        let shared = access.authorize(session, TokenKind::Session).await?;
        let options = SnapshotWindowOptions {
            row_limit: SNAPSHOT_ROW_LIMIT,
            user_turn_limit: Some(SNAPSHOT_USER_TURN_LIMIT),
            ..SnapshotWindowOptions::default()
        };
        let snapshot = access
            .orchestrator
            .get_thread_snapshot_window(&shared.thread_id, &options)
            .await
            .map_err(|_| GuestShareAccessError::Inactive)?;
        let mut projection = snapshot.projection;
        // The share can end between authorize and this read; the live tail starts after it.
        if !is_shared_by(&projection["thread"], &shared.share_id) {
            return Err(GuestShareAccessError::Inactive);
        }
        // Read once; a provider configured mid-share shows after the guest reconnects.
        let providers = (self.get_providers)().await;
        let view = view_of(&projection["thread"], &providers);
        let view = view.ok_or(GuestShareAccessError::Inactive)?;
        let items = projection
            .get_mut("turnItems")
            .and_then(Value::as_array_mut);
        items.into_iter().flatten().for_each(without_file_text);
        rows_without_file_text(projection.get_mut("visibleTurnItems"));
        // An owner's client can take a thread that has no wire form as it is stored. A guest may not.
        let projection = project_thread_projection_for_wire_by_value(&projection);
        let opening =
            bounded_thread_stream_snapshot_from_wire(BuildBoundedThreadStreamSnapshotInput {
                snapshot_sequence: snapshot.snapshot_sequence,
                projection: projection.ok_or(GuestShareAccessError::Inactive)?,
                ..BuildBoundedThreadStreamSnapshotInput::default()
            });

        let expiry = access.expiry(&shared);
        let sent = Arc::clone(&self.sent);
        let running = async move {
            let open = sent.open(&shared.share_id);
            open.remember(row_items(&opening["projection"]["visibleTurnItems"]));

            // Dropped with this stream, it ends the task that batches the events.
            let (reading, dropped) = oneshot::channel::<()>();
            let stored = access.orchestrator.stream_stored_events_from(StreamInput {
                thread_id: Some(shared.thread_id),
                after_sequence: Some(snapshot.snapshot_sequence as f64),
                ..StreamInput::default()
            });
            let items = stored.map(|stored| {
                let item = stored
                    .ok()
                    .and_then(|stored| thread_stream_event_item(&stored));
                item.map(Arc::unwrap_or_clone)
                    .ok_or_else(|| "a guest's thread events could not be read".to_owned())
            });
            let share_id = shared.share_id.clone();
            // Ending the source here flushes what is batched, so `ended` is not held back.
            let items = take_through(items, move |item| {
                item.as_ref()
                    .is_ok_and(|item| ends_share(&item["event"], &share_id))
            });
            let batched = coalesce_thread_live_stream(items.take_until(dropped));

            let share_id = shared.share_id;
            let live = batched
                .take_while(|item| ready(item.is_ok()))
                .filter_map(|item| ready(item.ok()))
                .flat_map(move |item| {
                    let _reading = &reading;
                    if item["event"]["type"] == "turn-item.updated" {
                        open.remember([&item["event"]["payload"]]);
                    }
                    stream::iter(guest_events(item, &share_id, &providers))
                });
            // `None` closes the stream, whether or not `ended` came before it.
            let live = live.map(Some).chain(stream::iter([None]));
            let expired = expiry.map(|()| Some(ended())).into_stream();
            let events = stream::iter([view_event(view), thread_event(opening)])
                .map(Some)
                .chain(stream::select(live, expired));
            let is_last =
                |event: &Option<Value>| event.as_ref().is_none_or(|event| event["type"] == "ended");
            take_through(events.boxed(), is_last)
                .filter_map(ready)
                .take_until(access.until_unserved(shared.host).boxed())
        };
        Ok(running.into_stream().flatten().boxed())
    }
}
