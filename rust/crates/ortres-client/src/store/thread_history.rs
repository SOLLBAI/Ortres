//! `state/threadHistoryMerge.ts`: puts an older history page into a timeline.

use super::id_table;
use super::row::{Row, number};
use super::thread_projection::{ThreadProjection, VisibleRow, is_local};
use super::thread_window::is_visible;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// One answer of the thread history route.
pub(super) struct HistoryPage {
    pub items: Vec<VisibleRow>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    subagents: Vec<Row>,
}

impl HistoryPage {
    pub fn decode(mut page: Value) -> Option<Self> {
        id_table::expand(&mut page, None);
        let mut list = |key: &str| match page.get_mut(key).map(Value::take) {
            Some(Value::Array(records)) => Some(records),
            _ => None,
        };
        let items = list("items")?
            .into_iter()
            .map(VisibleRow::decode)
            .collect::<Option<_>>()?;
        let subagents = list("subagents").unwrap_or_default();
        Some(Self {
            items,
            subagents: subagents.into_iter().map(Row::from).collect(),
            next_cursor: page
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_owned),
            has_more: page.get("hasMoreHistory")?.as_bool()?,
        })
    }

    /// Whether the page reaches the start of a turn. Steers join a running one; every other
    /// user message and every notification opens one.
    pub fn starts_turn(&self) -> bool {
        self.items.iter().any(|row| opens_turn(&row.item))
    }
}

pub(super) fn opens_turn(item: &Row) -> bool {
    match item.str("type") {
        Some("notification") => true,
        Some("user_message") => !matches!(
            item.str("inputIntent"),
            Some("steer" | "promoted_queued_to_steer")
        ),
        _ => false,
    }
}

/// `encodeThreadHistoryCursor`, for a live window that dropped rows the server still has.
pub(super) fn encode_cursor(snapshot_sequence: i64, oldest: &VisibleRow) -> String {
    let cursor = serde_json::json!({
        "v": 1,
        "seq": snapshot_sequence,
        "st": &*oldest.source_thread_id,
        "si": &*oldest.source_item_id,
        "p": 0,
    });
    base64url(cursor.to_string().as_bytes())
}

fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let bits = chunk
            .iter()
            .fold(0u32, |bits, byte| (bits << 8) | u32::from(*byte))
            << (8 * (3 - chunk.len()));
        for index in 0..=chunk.len() {
            let sextet = (bits >> (18 - 6 * index)) & 0x3f;
            out.push(char::from(ALPHABET[sextet as usize]));
        }
    }
    out
}

type Key = (Arc<str>, Arc<str>);

fn key(row: &VisibleRow) -> Key {
    (
        Arc::clone(&row.source_thread_id),
        Arc::clone(&row.source_item_id),
    )
}

/// The collapsed work a page fills in: the row that holds its cursor, and what is left.
pub(super) struct Work<'a> {
    pub anchor_id: &'a str,
    pub next_cursor: Option<&'a str>,
}

/// `mergeOlderHistoryIntoProjection` and `mergeOlderSubagentsIntoProjection`.
pub(super) fn merge_page(
    projection: &mut ThreadProjection,
    page: &HistoryPage,
    work: Option<Work>,
) {
    merge_items(projection, &page.items, work);
    let held: HashSet<&str> = projection.subagents.iter().map(Row::id).collect();
    // A record already held is newer.
    let mut subagents: Vec<Row> = page
        .subagents
        .iter()
        .filter(|agent| !held.contains(agent.id()))
        .cloned()
        .collect();
    if !subagents.is_empty() {
        subagents.extend(projection.subagents.iter().cloned());
        projection.subagents = Arc::new(subagents);
    }
}

fn merge_items(projection: &mut ThreadProjection, older: &[VisibleRow], work: Option<Work>) {
    let rows = Arc::clone(&projection.visible_turn_items);
    let section = match work {
        None => None,
        Some(work) => match Section::find(&rows, work) {
            Some(section) => Some(section),
            None => return,
        },
    };
    let current: HashMap<Key, &VisibleRow> = rows.iter().map(|row| (key(row), row)).collect();
    let rolled_back: HashSet<&str> = projection
        .runs
        .iter()
        .filter(|run| run.str("status") == Some("rolled_back"))
        .map(Row::id)
        .collect();
    let held: HashMap<&str, &Row> = projection
        .turn_items
        .iter()
        .map(|item| (item.id(), item))
        .collect();
    let mut keys = HashSet::new();
    let mut page: Vec<VisibleRow> = Vec::new();
    let mut new_items: Vec<Row> = Vec::new();
    let mut new_ids: HashSet<&str> = HashSet::new();
    for older in older {
        if section
            .as_ref()
            .is_some_and(|section| !section.holds(older))
        {
            continue;
        }
        let key = key(older);
        if keys.contains(&key) {
            continue;
        }
        let mut row = older.clone();
        let local = is_local(&projection.thread, older);
        if let Some(shown) = current.get(&key) {
            row = (*shown).clone();
        } else if local {
            // Hidden live items stay hidden. Snapshots also keep interrupt requests and pending
            // request cards outside the window; their history page shows them.
            if let Some(item) = held.get(&*older.source_item_id) {
                let returns = matches!(
                    item.str("type"),
                    Some("run_interrupt_request" | "approval_request" | "user_input_request")
                );
                if !returns || !is_visible(projection, item) {
                    continue;
                }
                row.item = (*item).clone();
            }
            // A rollback can arrive before the page of rows it removes.
            if row
                .item
                .str("runId")
                .is_some_and(|run| rolled_back.contains(run))
            {
                continue;
            }
        }
        if is_local(&projection.thread, &row)
            && !held.contains_key(&*older.source_item_id)
            && new_ids.insert(&older.source_item_id)
        {
            new_items.push(row.item.clone());
        }
        keys.insert(key);
        page.push(row);
    }
    if page.is_empty() && section.is_none() {
        return;
    }
    let mut anchor_item = None;
    let visible = match section {
        Some(section) => {
            let anchor = section.updated_anchor();
            if anchor.visibility == super::thread_projection::RowVisibility::Local {
                anchor_item = Some(anchor.item.clone());
            }
            section.fill(&rows, &anchor, page, &keys)
        }
        None => interleave(&rows, page, &keys),
    };
    if visible.len() == rows.len() && visible.iter().zip(&*rows).all(|(a, b)| a.is(b)) {
        return;
    }
    if !new_items.is_empty() {
        Arc::make_mut(&mut projection.turn_items).extend(new_items);
    }
    if let Some(item) = anchor_item {
        super::row::upsert(&mut projection.turn_items, item);
    }
    projection.visible_turn_items = Arc::new(visible);
}

/// `interleavePage`: a page is a contiguous range, so held rows before its first shared row are
/// older than the page, and new rows sit just before the next row both share.
fn interleave(
    current: &[VisibleRow],
    page: Vec<VisibleRow>,
    keys: &HashSet<Key>,
) -> Vec<VisibleRow> {
    let index: HashMap<Key, usize> = current
        .iter()
        .enumerate()
        .map(|(index, row)| (key(row), index))
        .collect();
    let mut merged = Vec::with_capacity(current.len() + page.len());
    let mut pending = Vec::new();
    let mut next = 0;
    let unshared = |range: std::ops::Range<usize>| {
        current[range]
            .iter()
            .filter(|row| !keys.contains(&key(row)))
            .cloned()
    };
    for row in page {
        let Some(&shared) = index.get(&key(&row)) else {
            pending.push(row);
            continue;
        };
        if shared >= next {
            merged.extend(unshared(next..shared + 1));
            next = shared + 1;
        }
        merged.append(&mut pending);
        merged.push(row);
    }
    merged.append(&mut pending);
    merged.extend(unshared(next..current.len()));
    merged
}

/// The rows one collapsed-work cursor covers, from its anchor to its last ordinal.
struct Section<'a> {
    start: usize,
    end: usize,
    anchor: VisibleRow,
    last_ordinal: i64,
    next_cursor: Option<&'a str>,
}

impl<'a> Section<'a> {
    fn find(rows: &[VisibleRow], work: Work<'a>) -> Option<Self> {
        let start = rows
            .iter()
            .position(|row| &*row.source_item_id == work.anchor_id)?;
        let anchor = rows[start].clone();
        let last_ordinal = number(anchor.item.get("deferredWork")?.get("lastOrdinal")?);
        let covered = rows[start + 1..].iter().take_while(|row| {
            row.source_thread_id == anchor.source_thread_id
                && row.visibility != super::thread_projection::RowVisibility::Synthetic
                && row.item.ordinal() <= last_ordinal
        });
        Some(Self {
            start,
            end: start + 1 + covered.count(),
            anchor,
            last_ordinal,
            next_cursor: work.next_cursor,
        })
    }

    fn holds(&self, row: &VisibleRow) -> bool {
        row.source_thread_id == self.anchor.source_thread_id
            && (self.anchor.item.ordinal()..=self.last_ordinal).contains(&row.item.ordinal())
    }

    fn updated_anchor(&self) -> VisibleRow {
        let item = self.anchor.item.with(|item| match self.next_cursor {
            Some(cursor) => item["deferredWork"]["cursor"] = cursor.into(),
            None => {
                item.as_object_mut()
                    .and_then(|fields| fields.shift_remove("deferredWork"));
            }
        });
        VisibleRow {
            item,
            ..self.anchor.clone()
        }
    }

    fn fill(
        &self,
        rows: &[VisibleRow],
        anchor: &VisibleRow,
        page: Vec<VisibleRow>,
        keys: &HashSet<Key>,
    ) -> Vec<VisibleRow> {
        let held = rows[self.start..self.end]
            .iter()
            .filter(|row| !keys.contains(&key(row)))
            .cloned();
        let mut section: Vec<VisibleRow> = page
            .into_iter()
            .chain(held)
            .map(|row| {
                if row.source_item_id == anchor.source_item_id {
                    anchor.clone()
                } else {
                    row
                }
            })
            .collect();
        section.sort_by_key(|row| row.item.ordinal());
        let mut visible = rows[..self.start].to_vec();
        visible.append(&mut section);
        visible.extend_from_slice(&rows[self.end..]);
        visible
    }
}
