//! One thread as the server projects it (`OrchestrationV2ThreadProjection`).

use super::id_table;
use super::row::Row;
use super::thread_bodies::restore_snapshot_bodies;
use serde_json::Value;
use std::sync::Arc;

pub type Rows = Arc<Vec<Row>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowVisibility {
    Local,
    /// From the thread this one was forked from.
    Inherited,
    Synthetic,
}

/// One row of the timeline; its position is its index.
#[derive(Clone, Debug, PartialEq)]
pub struct VisibleRow {
    pub visibility: RowVisibility,
    pub source_thread_id: Arc<str>,
    pub source_item_id: Arc<str>,
    pub item: Row,
}

impl VisibleRow {
    pub(super) fn decode(mut row: Value) -> Option<Self> {
        let text = |key| row.get(key).and_then(Value::as_str);
        let visibility = match text("visibility")? {
            "local" => RowVisibility::Local,
            "inherited" => RowVisibility::Inherited,
            _ => RowVisibility::Synthetic,
        };
        let source_thread_id = Arc::from(text("sourceThreadId")?);
        let source_item_id = Arc::from(text("sourceItemId")?);
        Some(Self {
            visibility,
            source_thread_id,
            source_item_id,
            item: Row::from(row.get_mut("item")?.take()),
        })
    }

    pub(super) fn local(item: Row) -> Self {
        Self {
            visibility: RowVisibility::Local,
            source_thread_id: Arc::from(item.str("threadId").unwrap_or_default()),
            source_item_id: Arc::from(item.id()),
            item,
        }
    }

    pub(super) fn is(&self, other: &Self) -> bool {
        self.item.is(&other.item)
            && self.visibility == other.visibility
            && self.source_thread_id == other.source_thread_id
            && self.source_item_id == other.source_item_id
    }
}

/// Cloning copies pointers only.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadProjection {
    pub thread: Row,
    pub runs: Rows,
    pub attempts: Rows,
    pub nodes: Rows,
    pub subagents: Rows,
    pub provider_sessions: Rows,
    pub provider_threads: Rows,
    pub provider_turns: Rows,
    pub runtime_requests: Rows,
    pub messages: Rows,
    pub plans: Rows,
    /// Items by id, hidden ones included. The timeline is [`Self::visible_turn_items`].
    pub turn_items: Rows,
    pub checkpoint_scopes: Rows,
    pub checkpoints: Rows,
    pub context_handoffs: Rows,
    pub context_transfers: Rows,
    pub visible_turn_items: Arc<Vec<VisibleRow>>,
    pub updated_at: Arc<str>,
}

impl ThreadProjection {
    /// Reads a full or bounded snapshot, undoing the compactions this client asks for
    /// (`compactIds`, `turnItemsOmitLocalVisible`, omitted bodies). `None` when it is unreadable.
    pub(super) fn from_snapshot(snapshot: &mut Value) -> Option<Self> {
        id_table::expand(snapshot, Some("projection"));
        let omits_visible = snapshot.get("turnItemsOmitLocalVisible") == Some(&Value::Bool(true));
        let mut projection = snapshot.get_mut("projection")?.take();
        let mut list = |key: &str| match projection.get_mut(key).map(Value::take) {
            Some(Value::Array(records)) => Some(records),
            _ => None,
        };
        let mut rows = |key: &str| -> Option<Rows> {
            Some(Arc::new(list(key)?.into_iter().map(Row::from).collect()))
        };
        let runs = rows("runs")?;
        let attempts = rows("attempts")?;
        let nodes = rows("nodes")?;
        let subagents = rows("subagents")?;
        let provider_sessions = rows("providerSessions")?;
        let provider_threads = rows("providerThreads")?;
        let provider_turns = rows("providerTurns")?;
        let runtime_requests = rows("runtimeRequests")?;
        let messages = rows("messages")?;
        let plans = rows("plans")?;
        let mut turn_items = rows("turnItems")?;
        let checkpoint_scopes = rows("checkpointScopes")?;
        let checkpoints = rows("checkpoints")?;
        let context_handoffs = rows("contextHandoffs")?;
        let context_transfers = rows("contextTransfers")?;
        let visible: Vec<VisibleRow> = list("visibleTurnItems")?
            .into_iter()
            .map(VisibleRow::decode)
            .collect::<Option<_>>()?;
        let thread = Row::from(projection.get_mut("thread")?.take());
        thread.str("id")?;
        if omits_visible {
            let local = visible
                .iter()
                .filter(|row| is_local(&thread, row))
                .map(|row| row.item.clone());
            turn_items = Arc::new(local.chain(turn_items.iter().cloned()).collect());
        }
        let updated_at = projection
            .get("updatedAt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        Some(restore_snapshot_bodies(Self {
            thread,
            runs,
            attempts,
            nodes,
            subagents,
            provider_sessions,
            provider_threads,
            provider_turns,
            runtime_requests,
            messages,
            plans,
            turn_items,
            checkpoint_scopes,
            checkpoints,
            context_handoffs,
            context_transfers,
            visible_turn_items: Arc::new(visible),
            updated_at: Arc::from(updated_at),
        }))
    }
}

/// `isLocalTimelineRow`
pub(super) fn is_local(thread: &Row, row: &VisibleRow) -> bool {
    row.visibility == RowVisibility::Local || &*row.source_thread_id == thread.id()
}
