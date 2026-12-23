#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/066_RepairClientSettlementTimestamps.ts`.

use std::collections::{HashMap, HashSet};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::payload_scalars::iso_millis;

const PAGE_SIZE: usize = 500;

// Manual settles have the same shape; only the affected builds' dense sweeps qualify.
const SETTLEMENTS: &str = "
    WITH
    legacy_settlements AS (
      SELECT
        stream_id AS thread_id,
        occurred_at,
        unixepoch(occurred_at, 'subsec') AS occurred_seconds
      FROM orchestration_events
      WHERE aggregate_kind = 'thread'
        AND event_type = 'thread.settled'
        AND actor_kind = 'client'
        AND application_event_version = 1
        AND json_type(payload_json, '$.settledAt') = 'text'
        AND json_extract(payload_json, '$.settledAt') = occurred_at
        AND json_extract(metadata_json, '$.origin.appVersion') IN ('0.0.35', '0.0.36', '0.0.37', '0.0.38')
        AND julianday(occurred_at) < julianday('2026-09-05T00:00:00.000Z')
    ),
    ordered AS (
      SELECT
        thread_id,
        occurred_at,
        occurred_seconds,
        occurred_seconds - LAG(occurred_seconds) OVER (ORDER BY occurred_seconds, thread_id)
          AS gap_seconds
      FROM legacy_settlements
    ),
    clustered AS (
      SELECT
        thread_id,
        occurred_at,
        occurred_seconds,
        SUM(CASE WHEN gap_seconds IS NULL OR gap_seconds > 30 THEN 1 ELSE 0 END)
          OVER (ORDER BY occurred_seconds, thread_id) AS cluster_id
      FROM ordered
    ),
    burst_clusters AS (
      SELECT
        cluster_id,
        COUNT(DISTINCT thread_id) AS distinct_thread_count,
        MAX(occurred_seconds) - MIN(occurred_seconds) AS span_seconds
      FROM clustered
      GROUP BY cluster_id
    ),
    automatic_settlements AS (
      SELECT clustered.thread_id, clustered.occurred_at
      FROM clustered
      JOIN burst_clusters ON burst_clusters.cluster_id = clustered.cluster_id
      WHERE burst_clusters.distinct_thread_count >= 10
        AND burst_clusters.span_seconds <= 120
    )
    SELECT DISTINCT thread_id, occurred_at FROM automatic_settlements
    ORDER BY thread_id, occurred_at
  ";

const LAST_USER_MESSAGE: &str = "
        SELECT created_at FROM projection_thread_messages
        WHERE thread_id = ?1 AND role = 'user'
          AND julianday(created_at) <= julianday(?2)
        ORDER BY julianday(created_at) DESC LIMIT 1
      ";

const EVENTS: &str = "
        SELECT sequence, event_type, occurred_at,
          json_extract(payload_json, '$.turnId') AS turn_id,
          json_extract(payload_json, '$.createdAt') AS created_at,
          json_extract(payload_json, '$.updatedAt') AS updated_at,
          json_extract(payload_json, '$.completedAt') AS completed_at,
          json_extract(payload_json, '$.role') AS role,
          json_extract(payload_json, '$.streaming') AS streaming,
          json_extract(payload_json, '$.session.status') AS status,
          json_extract(payload_json, '$.session.activeTurnId') AS session_turn_id,
          json_extract(payload_json, '$.session.updatedAt') AS session_updated_at,
          json_extract(payload_json, '$.checkpointTurnCount') AS checkpoint,
          json_extract(payload_json, '$.turnCount') AS turn_count
        FROM orchestration_events INDEXED BY idx_orch_events_stream_sequence
        WHERE aggregate_kind = 'thread' AND stream_id = ?1
          AND application_event_version = 1 AND sequence > ?2
          AND event_type IN (
            'thread.created', 'thread.turn-start-requested', 'thread.session-set',
            'thread.message-sent', 'thread.turn-interrupt-requested',
            'thread.turn-diff-completed', 'thread.reverted'
          )
        ORDER BY sequence LIMIT ?3
      ";

// V2 snapshots must retain the repair after a rebuild; V1 history stays immutable.
const REPAIRS: [&str; 3] = [
    "
        UPDATE projection_threads
        SET settled_at = COALESCE(?3, created_at)
        WHERE thread_id = ?1 AND settled_override = 'settled'
          AND settled_at = ?2
      ",
    "
        UPDATE orchestration_v2_projection_threads
        SET payload_json = json_set(payload_json, '$.settledAt',
          COALESCE(?3, json_extract(payload_json, '$.createdAt')))
        WHERE thread_id = ?1
          AND json_extract(payload_json, '$.settledOverride') = 'settled'
          AND json_extract(payload_json, '$.settledAt') = ?2
      ",
    "
        UPDATE orchestration_events
        SET payload_json = json_set(payload_json, '$.settledAt',
          COALESCE(?3, json_extract(payload_json, '$.createdAt'),
            json_extract(payload_json, '$.settledAt')))
        WHERE aggregate_kind = 'thread' AND stream_id = ?1
          AND application_event_version = 2
          AND json_extract(payload_json, '$.settledOverride') = 'settled'
          AND json_extract(payload_json, '$.settledAt') = ?2
      ",
];

struct Repair {
    occurred_at: String,
    cutoff: i64,
    activity_at: Option<String>,
    activity_time: Option<i64>,
}

fn record_activity(repairs: &mut [Repair], value: Option<&str>) {
    let Some((value, time)) = value.and_then(|value| Some((value, iso_millis(value)?))) else {
        return;
    };
    for repair in repairs {
        if time <= repair.cutoff && repair.activity_time.is_none_or(|latest| time > latest) {
            repair.activity_at = Some(value.to_owned());
            repair.activity_time = Some(time);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TurnState {
    Running,
    Completed,
    Interrupted,
    Error,
}

struct Turn {
    state: TurnState,
    checkpoint: Option<f64>,
}

struct Event {
    sequence: i64,
    event_type: String,
    occurred_at: String,
    turn_id: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
    completed_at: Option<String>,
    role: Option<String>,
    streaming: Option<f64>,
    status: Option<String>,
    session_turn_id: Option<String>,
    session_updated_at: Option<String>,
    checkpoint: Option<f64>,
    turn_count: Option<f64>,
}

impl Event {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            sequence: row.get("sequence")?,
            event_type: row.get("event_type")?,
            occurred_at: row.get("occurred_at")?,
            turn_id: text(row, "turn_id")?,
            created_at: text(row, "created_at")?,
            updated_at: text(row, "updated_at")?,
            completed_at: text(row, "completed_at")?,
            role: text(row, "role")?,
            streaming: number(row, "streaming")?,
            status: text(row, "status")?,
            session_turn_id: text(row, "session_turn_id")?,
            session_updated_at: text(row, "session_updated_at")?,
            checkpoint: number(row, "checkpoint")?,
            turn_count: number(row, "turn_count")?,
        })
    }
}

// Old payloads are not validated, so a field of another type reads as absent instead of failing.
fn text(row: &Row<'_>, column: &str) -> rusqlite::Result<Option<String>> {
    Ok(match row.get_ref(column)? {
        ValueRef::Text(value) => Some(String::from_utf8_lossy(value).into_owned()),
        _ => None,
    })
}

fn number(row: &Row<'_>, column: &str) -> rusqlite::Result<Option<f64>> {
    Ok(match row.get_ref(column)? {
        ValueRef::Integer(value) => Some(value as f64),
        ValueRef::Real(value) => Some(value),
        _ => None,
    })
}

/// 063 dropped `projection_turns`. Tracks open turns from retained V1 events so an idle session
/// stopping cannot masquerade as a turn finishing.
#[derive(Default)]
struct Turns {
    turns: HashMap<String, Turn>,
    running: HashSet<String>,
    active: Option<String>,
}

impl Turns {
    fn set(&mut self, id: &str, state: TurnState, checkpoint: Option<f64>) {
        self.turns.insert(id.to_owned(), Turn { state, checkpoint });
        if state == TurnState::Running {
            self.running.insert(id.to_owned());
        } else {
            self.running.remove(id);
        }
    }

    fn end(&mut self, id: &str, state: TurnState) {
        if let Some(turn) = self.turns.get_mut(id) {
            turn.state = state;
        }
        self.running.remove(id);
    }

    fn apply(&mut self, event: &Event, repairs: &mut [Repair]) {
        match event.event_type.as_str() {
            "thread.created" => *self = Self::default(),
            "thread.turn-start-requested" => {
                record_activity(repairs, event.created_at.as_deref());
            }
            "thread.session-set" => self.set_session(event, repairs),
            "thread.message-sent" => self.message_sent(event, repairs),
            "thread.turn-interrupt-requested" => {
                let Some(id) = event.turn_id.as_deref() else {
                    return;
                };
                record_activity(repairs, event.created_at.as_deref());
                let checkpoint = self.turns.get(id).and_then(|turn| turn.checkpoint);
                self.set(id, TurnState::Interrupted, checkpoint);
            }
            "thread.turn-diff-completed" => {
                let Some(id) = event.turn_id.as_deref() else {
                    return;
                };
                record_activity(repairs, event.completed_at.as_deref());
                let previous = self.turns.get(id).map(|turn| turn.state);
                let state = if self.active.as_deref() == Some(id) {
                    previous.unwrap_or(TurnState::Running)
                } else if previous == Some(TurnState::Interrupted) {
                    TurnState::Interrupted
                } else {
                    TurnState::Completed
                };
                self.set(id, state, event.checkpoint);
            }
            "thread.reverted" => {
                let turn_count = event.turn_count.unwrap_or(0.0);
                self.turns
                    .retain(|_, turn| turn.checkpoint.is_some_and(|at| at <= turn_count));
                let turns = &self.turns;
                self.running.retain(|id| turns.contains_key(id));
            }
            _ => {}
        }
    }

    fn set_session(&mut self, event: &Event, repairs: &mut [Repair]) {
        let status = event.status.as_deref();
        self.active = (status == Some("running"))
            .then(|| event.session_turn_id.clone())
            .flatten();
        let ended_at = event
            .session_updated_at
            .as_deref()
            .filter(|value| iso_millis(value).is_some())
            .unwrap_or(&event.occurred_at);
        if let Some(active) = self.active.clone() {
            let ended: Vec<String> = self
                .running
                .iter()
                .filter(|id| **id != active)
                .cloned()
                .collect();
            for id in ended {
                self.end(&id, TurnState::Completed);
                record_activity(repairs, Some(ended_at));
            }
            match self.turns.get(&active) {
                None => {
                    self.set(&active, TurnState::Running, None);
                    record_activity(repairs, Some(&event.occurred_at));
                }
                Some(turn) if turn.state == TurnState::Interrupted => {
                    let checkpoint = turn.checkpoint;
                    self.set(&active, TurnState::Running, checkpoint);
                }
                Some(_) => {}
            }
            return;
        }
        let state = match status {
            Some("error") => TurnState::Error,
            Some("interrupted" | "stopped") => TurnState::Interrupted,
            Some("idle" | "ready") => TurnState::Completed,
            _ => return,
        };
        for id in std::mem::take(&mut self.running) {
            self.end(&id, state);
            record_activity(repairs, Some(ended_at));
        }
    }

    fn message_sent(&mut self, event: &Event, repairs: &mut [Repair]) {
        let Some(id) = event.turn_id.as_deref() else {
            return;
        };
        if event.role.as_deref() != Some("assistant") {
            return;
        }
        record_activity(repairs, event.created_at.as_deref());
        let previous = self.turns.get(id).map(|turn| turn.state);
        if event.streaming == Some(0.0) && self.active.as_deref() != Some(id) {
            if matches!(previous, None | Some(TurnState::Running)) {
                record_activity(repairs, event.updated_at.as_deref());
            }
            match previous {
                None => self.set(id, TurnState::Completed, None),
                Some(TurnState::Running) => self.end(id, TurnState::Completed),
                Some(_) => {
                    self.running.remove(id);
                }
            }
        } else if previous.is_none() {
            self.set(id, TurnState::Running, None);
        }
    }
}

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    let settlements = conn
        .prepare(SETTLEMENTS)
        .and_then(|mut statement| {
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<(String, String)>>>()
        })
        .map_err(|error| error.to_string())?;
    for sweeps in settlements.chunk_by(|left, right| left.0 == right.0) {
        let mut repairs = sweeps
            .iter()
            .map(|(_, occurred_at)| {
                Ok(Repair {
                    occurred_at: occurred_at.clone(),
                    cutoff: iso_millis(occurred_at)
                        .ok_or_else(|| format!("Invalid settlement time: {occurred_at}"))?,
                    activity_at: None,
                    activity_time: None,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        repair_thread(conn, &sweeps[0].0, &mut repairs).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn repair_thread(
    conn: &Connection,
    thread_id: &str,
    repairs: &mut [Repair],
) -> rusqlite::Result<()> {
    let mut last_user_message = conn.prepare_cached(LAST_USER_MESSAGE)?;
    for index in 0..repairs.len() {
        let created_at: Option<String> = last_user_message
            .query_row(params![thread_id, repairs[index].occurred_at], |row| {
                row.get(0)
            })
            .optional()?;
        record_activity(repairs, created_at.as_deref());
    }

    let mut turns = Turns::default();
    let mut after_sequence = 0;
    let mut read_events = conn.prepare_cached(EVENTS)?;
    loop {
        let events = read_events
            .query_map(
                params![thread_id, after_sequence, PAGE_SIZE as i64],
                Event::read,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for event in &events {
            turns.apply(event, repairs);
        }
        match events.last() {
            Some(last) if events.len() == PAGE_SIZE => after_sequence = last.sequence,
            _ => break,
        }
    }

    for repair in repairs.iter() {
        for sql in REPAIRS {
            conn.execute(
                sql,
                params![thread_id, repair.occurred_at, repair.activity_at],
            )?;
        }
    }
    Ok(())
}
