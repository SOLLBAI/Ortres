use std::sync::atomic::{AtomicI64, Ordering};

use crate::terminal_output::{
    EMPTY_TERMINAL_OUTPUT_STATE, TerminalOutputState, append_output, clear_output, reset_output,
};

static TERMINAL_ATTACH_GENERATION: AtomicI64 = AtomicI64::new(0);

fn next_attach_generation() -> i64 {
    TERMINAL_ATTACH_GENERATION.fetch_add(1, Ordering::Relaxed) + 1
}

// ISO parse/format copy from ortresd::iso as private, per spec
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn format_iso(millis: i64) -> Option<String> {
    const MAX: i64 = 253_402_300_799_999;
    if !(0..=MAX).contains(&millis) {
        return None;
    }
    let (year, month, day) = civil_from_days(millis.div_euclid(86_400_000));
    let of_day = millis.rem_euclid(86_400_000);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1_000 % 60,
        of_day % 1_000
    ))
}

fn parse_iso(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let shape = b"0000-00-00T00:00:00.000Z";
    if bytes.len() != shape.len()
        || !bytes.iter().zip(shape).all(|(byte, want)| {
            if *want == b'0' {
                byte.is_ascii_digit()
            } else {
                byte == want
            }
        })
    {
        return None;
    }
    let number =
        |range: std::ops::Range<usize>| -> Option<i64> { text.get(range)?.parse::<i64>().ok() };
    let days = days_from_civil(number(0..4)?, number(5..7)?, number(8..10)?);
    let millis = days * 86_400_000
        + number(11..13)? * 3_600_000
        + number(14..16)? * 60_000
        + number(17..19)? * 1_000
        + number(20..23)?;
    (format_iso(millis)? == text).then_some(millis)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalSessionStatus {
    Starting,
    Running,
    Exited,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalStatus {
    Starting,
    Running,
    Exited,
    Error,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalGrid {
    pub cols: u32,
    pub rows: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSessionSnapshot {
    pub status: TerminalSessionStatus,
    pub history: String,
    pub updated_at: String,
    pub cols: Option<u32>,
    pub rows: Option<u32>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSummary {
    pub thread_id: String,
    pub terminal_id: String,
    pub status: TerminalSessionStatus,
    pub has_running_subprocess: bool,
    pub label: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalAttachStreamEvent {
    Snapshot {
        snapshot: TerminalSessionSnapshot,
    },
    Output {
        data: String,
    },
    Exited,
    Closed,
    Error {
        message: String,
    },
    Cleared,
    Restarted {
        snapshot: TerminalSessionSnapshot,
    },
    Activity {
        cols: Option<u32>,
        rows: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalMetadataStreamEvent {
    Snapshot {
        terminals: Vec<TerminalSummary>,
    },
    Upsert {
        terminal: TerminalSummary,
    },
    Remove {
        thread_id: String,
        terminal_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalBufferState {
    pub output: TerminalOutputState,
    pub grid: Option<TerminalGrid>,
    pub status: TerminalStatus,
    pub error: Option<String>,
    pub updated_at: Option<String>,
    pub version: u64,
    pub lifecycle_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSessionState {
    pub summary: Option<TerminalSummary>,
    pub output: TerminalOutputState,
    pub grid: Option<TerminalGrid>,
    pub status: TerminalStatus,
    pub error: Option<String>,
    pub has_running_subprocess: bool,
    pub updated_at: Option<String>,
    pub version: u64,
    pub lifecycle_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownTerminalSessionTarget {
    pub environment_id: String,
    pub thread_id: String,
    pub terminal_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownTerminalSession {
    pub target: KnownTerminalSessionTarget,
    pub state: TerminalSessionState,
}

pub const EMPTY_TERMINAL_BUFFER_STATE: TerminalBufferState = TerminalBufferState {
    output: EMPTY_TERMINAL_OUTPUT_STATE,
    grid: None,
    status: TerminalStatus::Closed,
    error: None,
    updated_at: None,
    version: 0,
    lifecycle_version: 0,
};

pub const EMPTY_TERMINAL_SESSION_STATE: TerminalSessionState = TerminalSessionState {
    summary: None,
    output: EMPTY_TERMINAL_OUTPUT_STATE,
    grid: None,
    status: TerminalStatus::Closed,
    error: None,
    has_running_subprocess: false,
    updated_at: None,
    version: 0,
    lifecycle_version: 0,
};

pub fn select_running_subprocess_terminal_ids(sessions: &[KnownTerminalSession]) -> Vec<String> {
    sessions
        .iter()
        .filter(|s| s.state.has_running_subprocess)
        .map(|s| s.target.terminal_id.clone())
        .collect()
}

fn next_grid(
    current: Option<TerminalGrid>,
    snapshot: &TerminalSessionSnapshot,
) -> Option<TerminalGrid> {
    let (Some(cols), Some(rows)) = (snapshot.cols, snapshot.rows) else {
        return current;
    };
    let new_grid = TerminalGrid { cols, rows };
    if let Some(cur) = current
        && cur.cols == new_grid.cols
        && cur.rows == new_grid.rows
    {
        return current;
    }
    Some(new_grid)
}

fn next_grid_activity(
    current: Option<TerminalGrid>,
    cols: Option<u32>,
    rows: Option<u32>,
) -> Option<TerminalGrid> {
    let (Some(cols), Some(rows)) = (cols, rows) else {
        return current;
    };
    let new_grid = TerminalGrid { cols, rows };
    if let Some(cur) = current
        && cur.cols == new_grid.cols
        && cur.rows == new_grid.rows
    {
        return current;
    }
    Some(new_grid)
}

pub fn next_terminal_attach_seed_state() -> TerminalBufferState {
    let generation = next_attach_generation();
    let mut output = EMPTY_TERMINAL_OUTPUT_STATE;
    output.generation = generation;
    TerminalBufferState {
        output,
        grid: None,
        status: TerminalStatus::Closed,
        error: None,
        updated_at: None,
        version: 0,
        lifecycle_version: 0,
    }
}

fn terminal_buffer_state_from_snapshot(
    current: &TerminalBufferState,
    snapshot: &TerminalSessionSnapshot,
    max_buffer_bytes: i64,
) -> TerminalBufferState {
    let output = reset_output(&current.output, &snapshot.history, max_buffer_bytes);
    let grid = next_grid(current.grid, snapshot);
    let status = match snapshot.status {
        TerminalSessionStatus::Starting => TerminalStatus::Starting,
        TerminalSessionStatus::Running => TerminalStatus::Running,
        TerminalSessionStatus::Exited => TerminalStatus::Exited,
        TerminalSessionStatus::Error => TerminalStatus::Error,
    };
    TerminalBufferState {
        output,
        grid,
        status,
        error: snapshot.error.clone(),
        updated_at: Some(snapshot.updated_at.clone()),
        version: current.version + 1,
        lifecycle_version: current.lifecycle_version,
    }
}

fn latest_timestamp(left: Option<&str>, right: Option<&str>) -> Option<String> {
    match (left, right) {
        (None, None) => None,
        (Some(l), None) => Some(l.to_owned()),
        (None, Some(r)) => Some(r.to_owned()),
        (Some(l), Some(r)) => {
            let pl = parse_iso(l);
            let pr = parse_iso(r);
            match (pl, pr) {
                (Some(lv), Some(rv)) => {
                    if lv >= rv {
                        Some(l.to_owned())
                    } else {
                        Some(r.to_owned())
                    }
                }
                (Some(_), None) => Some(r.to_owned()), // right is NaN, comparison false, right wins per spec? Actually right wins when left NaN? Spec: Any other text counts as NaN, comparison with NaN is false, so right side wins.
                (None, Some(_)) => Some(r.to_owned()),
                (None, None) => Some(r.to_owned()),
            }
        }
    }
}

pub fn combine_terminal_session_state(
    summary: Option<&TerminalSummary>,
    buffer: &TerminalBufferState,
) -> TerminalSessionState {
    let status = if buffer.version > 0 {
        buffer.status
    } else if let Some(s) = summary {
        match s.status {
            TerminalSessionStatus::Starting => TerminalStatus::Starting,
            TerminalSessionStatus::Running => TerminalStatus::Running,
            TerminalSessionStatus::Exited => TerminalStatus::Exited,
            TerminalSessionStatus::Error => TerminalStatus::Error,
        }
    } else {
        buffer.status
    };
    let has_running = summary.map(|s| s.has_running_subprocess).unwrap_or(false);
    let updated_at = latest_timestamp(
        summary.map(|s| s.updated_at.as_str()),
        buffer.updated_at.as_deref(),
    );
    TerminalSessionState {
        summary: summary.cloned(),
        output: buffer.output.clone(),
        grid: buffer.grid,
        status,
        error: buffer.error.clone(),
        has_running_subprocess: has_running,
        updated_at,
        version: buffer.version,
        lifecycle_version: buffer.lifecycle_version,
    }
}

pub fn apply_terminal_attach_stream_event(
    current: &TerminalBufferState,
    event: &TerminalAttachStreamEvent,
    max_buffer_bytes: i64,
) -> TerminalBufferState {
    match event {
        TerminalAttachStreamEvent::Snapshot { snapshot } => {
            if current.version == 0 {
                terminal_buffer_state_from_snapshot(current, snapshot, max_buffer_bytes)
            } else {
                let mut bumped_output = current.output.clone();
                bumped_output.generation = next_attach_generation();
                let bumped = TerminalBufferState {
                    output: bumped_output,
                    grid: current.grid,
                    status: current.status,
                    error: current.error.clone(),
                    updated_at: current.updated_at.clone(),
                    version: current.version,
                    lifecycle_version: current.lifecycle_version,
                };
                let mut next =
                    terminal_buffer_state_from_snapshot(&bumped, snapshot, max_buffer_bytes);
                next.lifecycle_version = current.lifecycle_version + 1;
                next
            }
        }
        TerminalAttachStreamEvent::Restarted { snapshot } => {
            let mut next = terminal_buffer_state_from_snapshot(current, snapshot, max_buffer_bytes);
            next.lifecycle_version = current.lifecycle_version + 1;
            next
        }
        TerminalAttachStreamEvent::Output { data } => {
            let output = append_output(&current.output, data, max_buffer_bytes);
            let status = if current.status == TerminalStatus::Closed {
                TerminalStatus::Running
            } else {
                current.status
            };
            TerminalBufferState {
                output,
                grid: current.grid,
                status,
                error: None,
                updated_at: current.updated_at.clone(),
                version: current.version + 1,
                lifecycle_version: current.lifecycle_version,
            }
        }
        TerminalAttachStreamEvent::Cleared => {
            let output = clear_output(&current.output, max_buffer_bytes);
            TerminalBufferState {
                output,
                grid: current.grid,
                status: current.status,
                error: None,
                updated_at: current.updated_at.clone(),
                version: current.version + 1,
                lifecycle_version: current.lifecycle_version,
            }
        }
        TerminalAttachStreamEvent::Exited => TerminalBufferState {
            output: current.output.clone(),
            grid: current.grid,
            status: TerminalStatus::Exited,
            error: None,
            updated_at: current.updated_at.clone(),
            version: current.version + 1,
            lifecycle_version: current.lifecycle_version,
        },
        TerminalAttachStreamEvent::Closed => TerminalBufferState {
            output: current.output.clone(),
            grid: current.grid,
            status: TerminalStatus::Closed,
            error: None,
            updated_at: current.updated_at.clone(),
            version: current.version + 1,
            lifecycle_version: current.lifecycle_version,
        },
        TerminalAttachStreamEvent::Error { message } => TerminalBufferState {
            output: current.output.clone(),
            grid: current.grid,
            status: TerminalStatus::Error,
            error: Some(message.clone()),
            updated_at: current.updated_at.clone(),
            version: current.version + 1,
            lifecycle_version: current.lifecycle_version,
        },
        TerminalAttachStreamEvent::Activity { cols, rows } => {
            let new_grid = next_grid_activity(current.grid, *cols, *rows);
            if new_grid == current.grid {
                return current.clone();
            }
            TerminalBufferState {
                output: current.output.clone(),
                grid: new_grid,
                status: current.status,
                error: current.error.clone(),
                updated_at: current.updated_at.clone(),
                version: current.version,
                lifecycle_version: current.lifecycle_version,
            }
        }
    }
}

pub fn apply_terminal_metadata_stream_event(
    current: &[TerminalSummary],
    event: &TerminalMetadataStreamEvent,
) -> Vec<TerminalSummary> {
    match event {
        TerminalMetadataStreamEvent::Snapshot { terminals } => terminals.clone(),
        TerminalMetadataStreamEvent::Remove {
            thread_id,
            terminal_id,
        } => current
            .iter()
            .filter(|t| !(t.thread_id == *thread_id && t.terminal_id == *terminal_id))
            .cloned()
            .collect(),
        TerminalMetadataStreamEvent::Upsert { terminal } => {
            let mut out: Vec<TerminalSummary> = current
                .iter()
                .filter(|t| {
                    !(t.thread_id == terminal.thread_id && t.terminal_id == terminal.terminal_id)
                })
                .cloned()
                .collect();
            out.push(terminal.clone());
            out
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::{
        EMPTY_TERMINAL_BUFFER_STATE, EMPTY_TERMINAL_SESSION_STATE, KnownTerminalSession,
        KnownTerminalSessionTarget, TerminalAttachStreamEvent, TerminalBufferState, TerminalGrid,
        TerminalMetadataStreamEvent, TerminalSessionSnapshot, TerminalSessionState,
        TerminalSessionStatus, TerminalStatus, TerminalSummary, apply_terminal_attach_stream_event,
        apply_terminal_metadata_stream_event, combine_terminal_session_state,
        next_terminal_attach_seed_state, select_running_subprocess_terminal_ids,
    };
    use crate::terminal_output::{
        DEFAULT_MAX_TERMINAL_BUFFER_BYTES, INITIAL_TERMINAL_OUTPUT_CURSOR, TerminalOutputCursor,
        TerminalOutputUpdate, read_terminal_output_update, retained_terminal_history,
        terminal_output_text,
    };

    const DEFAULT_MAX: i64 = DEFAULT_MAX_TERMINAL_BUFFER_BYTES as i64;
    const UPDATED_AT: &str = "2026-04-01T00:00:00.000Z";

    fn base_snapshot() -> TerminalSessionSnapshot {
        TerminalSessionSnapshot {
            status: TerminalSessionStatus::Running,
            history: "hello".to_string(),
            updated_at: UPDATED_AT.to_string(),
            cols: None,
            rows: None,
            error: None,
        }
    }

    fn snapshot_with(history: &str) -> TerminalSessionSnapshot {
        TerminalSessionSnapshot {
            history: history.to_string(),
            ..base_snapshot()
        }
    }

    fn attach(
        current: &TerminalBufferState,
        event: TerminalAttachStreamEvent,
        max_buffer_bytes: i64,
    ) -> TerminalBufferState {
        apply_terminal_attach_stream_event(current, &event, max_buffer_bytes)
    }

    fn attach_default(
        current: &TerminalBufferState,
        event: TerminalAttachStreamEvent,
    ) -> TerminalBufferState {
        attach(current, event, DEFAULT_MAX)
    }

    fn output_event(data: &str) -> TerminalAttachStreamEvent {
        TerminalAttachStreamEvent::Output {
            data: data.to_string(),
        }
    }

    fn snapshot_event(snapshot: TerminalSessionSnapshot) -> TerminalAttachStreamEvent {
        TerminalAttachStreamEvent::Snapshot { snapshot }
    }

    fn summary(
        thread_id: &str,
        terminal_id: &str,
        status: TerminalSessionStatus,
        label: &str,
    ) -> TerminalSummary {
        TerminalSummary {
            thread_id: thread_id.to_string(),
            terminal_id: terminal_id.to_string(),
            status,
            has_running_subprocess: false,
            label: label.to_string(),
            updated_at: UPDATED_AT.to_string(),
        }
    }

    fn update_result(update: &TerminalOutputUpdate) -> (&'static str, String) {
        match update {
            TerminalOutputUpdate::None { .. } => ("none", String::new()),
            TerminalOutputUpdate::Reset { data, .. } => ("reset", data.clone()),
            TerminalOutputUpdate::Append { data, .. } => ("append", data.clone()),
        }
    }

    fn update_cursor(update: &TerminalOutputUpdate) -> TerminalOutputCursor {
        match update {
            TerminalOutputUpdate::None { cursor }
            | TerminalOutputUpdate::Reset { cursor, .. }
            | TerminalOutputUpdate::Append { cursor, .. } => *cursor,
        }
    }

    #[test]
    fn prefers_live_attach_status_over_stale_metadata_after_the_attach_stream_starts() {
        let terminals = apply_terminal_metadata_stream_event(
            &[],
            &TerminalMetadataStreamEvent::Snapshot {
                terminals: vec![summary(
                    "thread-1",
                    "term-1",
                    TerminalSessionStatus::Running,
                    "Terminal 1",
                )],
            },
        );
        let attached = attach_default(
            &EMPTY_TERMINAL_BUFFER_STATE,
            TerminalAttachStreamEvent::Error {
                message: "Terminal disconnected.".to_string(),
            },
        );
        let combined = combine_terminal_session_state(Some(&terminals[0]), &attached);
        assert_eq!(combined.status, TerminalStatus::Error);
        assert_eq!(combined.error.as_deref(), Some("Terminal disconnected."));
        assert_eq!(combined.version, 1);
    }

    #[test]
    fn keeps_a_startup_failure_carried_by_an_attach_snapshot() {
        let mut snapshot = base_snapshot();
        snapshot.status = TerminalSessionStatus::Error;
        snapshot.error = Some("Failed to spawn PTY.".to_string());
        let attached = attach_default(&next_terminal_attach_seed_state(), snapshot_event(snapshot));
        assert_eq!(attached.status, TerminalStatus::Error);
        assert_eq!(attached.error.as_deref(), Some("Failed to spawn PTY."));
    }

    #[test]
    fn follows_the_shared_pty_grid_from_snapshots_and_activity_without_disturbing_output() {
        let mut sized = base_snapshot();
        sized.cols = Some(130);
        sized.rows = Some(15);
        let attached = attach_default(&next_terminal_attach_seed_state(), snapshot_event(sized));
        let activity = |cols: Option<u32>, rows: Option<u32>| TerminalAttachStreamEvent::Activity {
            cols,
            rows,
        };
        let narrowed = attach_default(&attached, activity(Some(54), Some(15)));
        let unchanged = attach_default(
            &attach_default(&narrowed, activity(None, None)),
            activity(Some(54), Some(15)),
        );
        assert_eq!(
            attached.grid,
            Some(TerminalGrid {
                cols: 130,
                rows: 15
            })
        );
        assert_eq!(
            narrowed,
            TerminalBufferState {
                grid: Some(TerminalGrid { cols: 54, rows: 15 }),
                ..attached.clone()
            }
        );
        assert_eq!(unchanged, narrowed);
    }

    #[test]
    fn preserves_a_bom_code_point_at_a_new_output_chunk_boundary() {
        let initial = attach_default(
            &EMPTY_TERMINAL_BUFFER_STATE,
            snapshot_event(snapshot_with("")),
        );
        let cursor = update_cursor(&read_terminal_output_update(
            &initial.output,
            &INITIAL_TERMINAL_OUTPUT_CURSOR,
        ));
        let data = format!("{}\u{FEFF}{}", "x".repeat(16_384), "y".repeat(20));
        let state = attach_default(&initial, output_event(&data));
        assert_eq!(terminal_output_text(&state.output), data);
        assert_eq!(
            update_result(&read_terminal_output_update(&state.output, &cursor)),
            ("append", data.clone())
        );
        assert_eq!(state.output.retained_bytes, data.len());
    }

    #[test]
    fn preserves_a_leading_bom_in_the_retained_snapshot_tail() {
        let state = attach(
            &EMPTY_TERMINAL_BUFFER_STATE,
            snapshot_event(snapshot_with("discard\u{FEFF}tail")),
            7,
        );
        assert_eq!(terminal_output_text(&state.output), "\u{FEFF}tail");
        assert_eq!(state.output.retained_bytes, 7);
        let server_tail = retained_terminal_history("discard\u{FEFF}tail", 7);
        let from_server = attach(
            &EMPTY_TERMINAL_BUFFER_STATE,
            snapshot_event(snapshot_with(&server_tail)),
            7,
        );
        assert_eq!(from_server, state);
    }

    #[test]
    fn trims_whole_unicode_code_points_from_a_partially_retained_chunk() {
        let mut state = attach(
            &EMPTY_TERMINAL_BUFFER_STATE,
            snapshot_event(snapshot_with("é界🙂end")),
            12,
        );
        let mut cursor = update_cursor(&read_terminal_output_update(
            &state.output,
            &INITIAL_TERMINAL_OUTPUT_CURSOR,
        ));
        for (data, expected, retained_bytes) in [
            ("x", "界🙂endx", 11usize),
            ("yz", "🙂endxyz", 10),
            ("abc", "endxyzabc", 9),
        ] {
            state = attach(&state, output_event(data), 12);
            let update = read_terminal_output_update(&state.output, &cursor);
            assert_eq!(update_result(&update), ("append", data.to_string()));
            assert_eq!(terminal_output_text(&state.output), expected);
            assert_eq!(state.output.retained_bytes, retained_bytes);
            cursor = update_cursor(&update);
        }
    }

    #[test]
    fn does_not_retain_the_tail_of_a_control_sequence_whose_introducer_was_trimmed() {
        let cases: [(&str, i64); 3] = [
            ("prefix\u{1b}[31mOK", 6),
            ("prefix\u{1b}]0;HIDDEN\u{7}OK", 10),
            ("prefix\u{1b}]0;HIDDEN\u{7}OK", 4),
        ];
        let replayable = |written: &str, history: &str| -> bool {
            if matches!(written, "" | "O" | "K" | "OK") {
                return true;
            }
            let suffix = &history["prefix".len()..];
            written
                .strip_suffix(suffix)
                .is_some_and(|prefix| prefix.chars().all(|c| c.is_ascii_lowercase()))
        };
        for (history, max_bytes) in cases {
            let state = attach(
                &EMPTY_TERMINAL_BUFFER_STATE,
                snapshot_event(snapshot_with(history)),
                max_bytes,
            );
            assert_eq!(terminal_output_text(&state.output), "OK");

            let mut live = attach(
                &EMPTY_TERMINAL_BUFFER_STATE,
                snapshot_event(snapshot_with("")),
                max_bytes,
            );
            let mut readers: Vec<(TerminalOutputCursor, String)> =
                vec![(INITIAL_TERMINAL_OUTPUT_CURSOR, String::new())];
            for ch in history.chars() {
                live = attach(&live, output_event(&ch.to_string()), max_bytes);
                readers.push((INITIAL_TERMINAL_OUTPUT_CURSOR, String::new()));
                for reader in &mut readers {
                    let update = read_terminal_output_update(&live.output, &reader.0);
                    match &update {
                        TerminalOutputUpdate::Reset { data, cursor } => {
                            reader.1 = data.clone();
                            reader.0 = *cursor;
                        }
                        TerminalOutputUpdate::Append { data, cursor } => {
                            reader.1.push_str(data);
                            reader.0 = *cursor;
                        }
                        TerminalOutputUpdate::None { cursor } => reader.0 = *cursor,
                    }
                }
            }
            assert_eq!(readers[0].1, history);
            for (_, written) in &readers {
                assert!(
                    replayable(written, history),
                    "written {written:?} for history {history:?}"
                );
            }
            assert_eq!(terminal_output_text(&live.output), "OK");
        }
    }

    #[test]
    fn delivers_all_output_when_several_events_arrive_before_a_renderer_reads() {
        let initial = attach_default(
            &EMPTY_TERMINAL_BUFFER_STATE,
            snapshot_event(base_snapshot()),
        );
        let cursor = update_cursor(&read_terminal_output_update(
            &initial.output,
            &INITIAL_TERMINAL_OUTPUT_CURSOR,
        ));
        let mut state = initial;
        for data in [" one", " two", " three"] {
            state = attach_default(&state, output_event(data));
        }
        let update = read_terminal_output_update(&state.output, &cursor);
        assert_eq!(
            update_result(&update),
            ("append", " one two three".to_string())
        );
        let (kind, _) = update_result(&read_terminal_output_update(
            &state.output,
            &update_cursor(&update),
        ));
        assert_eq!(kind, "none");
    }

    #[test]
    fn bounds_historical_chunk_inspection_when_reading_new_tail_output() {
        let mut state = attach_default(
            &EMPTY_TERMINAL_BUFFER_STATE,
            snapshot_event(snapshot_with("")),
        );
        for _ in 0..512 {
            state = attach_default(&state, output_event("history\r\n"));
        }
        let cursor = update_cursor(&read_terminal_output_update(
            &state.output,
            &INITIAL_TERMINAL_OUTPUT_CURSOR,
        ));
        let next = attach_default(&state, output_event("latest\r\n"));
        let update = read_terminal_output_update(&next.output, &cursor);
        assert_eq!(update_result(&update), ("append", "latest\r\n".to_string()));
    }

    #[test]
    fn preserves_the_byte_limited_tail_and_resets_a_cursor_before_a_partially_trimmed_chunk() {
        let initial = attach_default(
            &EMPTY_TERMINAL_BUFFER_STATE,
            snapshot_event(snapshot_with("")),
        );
        let stale_cursor = update_cursor(&read_terminal_output_update(
            &initial.output,
            &INITIAL_TERMINAL_OUTPUT_CURSOR,
        ));
        let first = attach_default(&initial, output_event("hello"));
        let caught_up_cursor =
            update_cursor(&read_terminal_output_update(&first.output, &stale_cursor));
        let state = attach(&first, output_event(" world"), 8);
        assert_eq!(
            update_result(&read_terminal_output_update(
                &state.output,
                &caught_up_cursor
            )),
            ("append", " world".to_string())
        );
        assert_eq!(
            update_result(&read_terminal_output_update(&state.output, &stale_cursor)),
            ("reset", "lo world".to_string())
        );
        assert_eq!(state.output.retained_bytes, 8);
    }

    #[test]
    fn resets_for_repeated_snapshots_and_restart_even_when_output_text_repeats_and_erases_on_clear()
    {
        let mut state = attach_default(
            &EMPTY_TERMINAL_BUFFER_STATE,
            snapshot_event(base_snapshot()),
        );
        let mut cursor = update_cursor(&read_terminal_output_update(
            &state.output,
            &INITIAL_TERMINAL_OUTPUT_CURSOR,
        ));
        let attached_generation = state.output.generation;
        state = attach_default(&state, snapshot_event(base_snapshot()));
        let repeated = read_terminal_output_update(&state.output, &cursor);
        assert_eq!(update_result(&repeated), ("reset", "hello".to_string()));
        assert_eq!(state.version, 2);
        assert_ne!(state.output.generation, attached_generation);
        cursor = update_cursor(&repeated);

        state = attach_default(&state, TerminalAttachStreamEvent::Cleared);
        let erase = "\u{1b}[H\u{1b}[2J\u{1b}[3J";
        let cleared = read_terminal_output_update(&state.output, &cursor);
        assert_eq!(update_result(&cleared), ("append", erase.to_string()));
        assert_eq!(
            update_result(&read_terminal_output_update(
                &state.output,
                &INITIAL_TERMINAL_OUTPUT_CURSOR
            )),
            ("reset", format!("hello{erase}"))
        );
        assert_eq!(terminal_output_text(&state.output), "");
        let after_clear = attach_default(&state, output_event("next"));
        assert_eq!(terminal_output_text(&after_clear.output), "next");
        state = attach_default(
            &state,
            TerminalAttachStreamEvent::Restarted {
                snapshot: base_snapshot(),
            },
        );
        assert_eq!(
            update_result(&read_terminal_output_update(
                &state.output,
                &update_cursor(&cleared)
            )),
            ("reset", "hello".to_string())
        );
        assert_eq!(state.lifecycle_version, 2);
    }

    #[test]
    fn does_not_reuse_a_renderer_cursor_when_a_fresh_attach_has_matching_counters() {
        let first = attach_default(
            &next_terminal_attach_seed_state(),
            snapshot_event(base_snapshot()),
        );
        let cursor = update_cursor(&read_terminal_output_update(
            &first.output,
            &INITIAL_TERMINAL_OUTPUT_CURSOR,
        ));
        let next = attach_default(
            &next_terminal_attach_seed_state(),
            snapshot_event(snapshot_with("other")),
        );
        assert_eq!(next.output.reset_version, first.output.reset_version);
        assert_eq!(next.output.next_offset, first.output.next_offset);
        assert_eq!(
            update_result(&read_terminal_output_update(&next.output, &cursor)),
            ("reset", "other".to_string())
        );
        assert_eq!(next.lifecycle_version, 0);
    }

    #[test]
    fn appends_every_unread_character_across_a_compaction_boundary() {
        let mut state = attach_default(
            &EMPTY_TERMINAL_BUFFER_STATE,
            snapshot_event(snapshot_with("")),
        );
        let mut cursor = update_cursor(&read_terminal_output_update(
            &state.output,
            &INITIAL_TERMINAL_OUTPUT_CURSOR,
        ));
        let alphabet = ["x", "é", "界", "🙂"];
        let writes: Vec<String> = (0..1200)
            .map(|index| alphabet[index % 4].to_string())
            .collect();
        for (index, data) in writes.iter().enumerate() {
            state = attach_default(&state, output_event(data));
            if index == 99 {
                cursor = update_cursor(&read_terminal_output_update(&state.output, &cursor));
            }
        }
        let expected: String = writes[100..].concat();
        assert_eq!(
            update_result(&read_terminal_output_update(&state.output, &cursor)),
            ("append", expected)
        );
    }

    #[test]
    fn additional_buffer_state_shapes() {
        let s = attach_default(
            &EMPTY_TERMINAL_BUFFER_STATE,
            snapshot_event(base_snapshot()),
        );
        assert_eq!(
            (
                s.output.retained_bytes,
                s.output.next_offset,
                s.output.reset_version,
                s.output.chunks.len()
            ),
            (5, 5, 1, 1)
        );
        assert_eq!(s.status, TerminalStatus::Running);
        assert_eq!(s.error, None);
        assert_eq!(s.updated_at.as_deref(), Some(UPDATED_AT));
        assert_eq!((s.version, s.lifecycle_version), (1, 0));
        assert_eq!(s.grid, None);

        let from_output = attach_default(&EMPTY_TERMINAL_BUFFER_STATE, output_event("hi"));
        assert_eq!(
            (
                from_output.output.retained_bytes,
                from_output.output.next_offset,
                from_output.output.reset_version,
                from_output.output.chunks.len()
            ),
            (2, 2, 0, 1)
        );
        assert_eq!(from_output.status, TerminalStatus::Running);
        assert_eq!(from_output.error, None);
        assert_eq!(from_output.updated_at, None);
        assert_eq!((from_output.version, from_output.lifecycle_version), (1, 0));

        let exited = attach_default(&s, TerminalAttachStreamEvent::Exited);
        assert_eq!((exited.status, exited.version), (TerminalStatus::Exited, 2));
        let closed = attach_default(&s, TerminalAttachStreamEvent::Closed);
        assert_eq!((closed.status, closed.version), (TerminalStatus::Closed, 2));
        let error = attach_default(
            &s,
            TerminalAttachStreamEvent::Error {
                message: "boom".to_string(),
            },
        );
        assert_eq!(
            (error.status, error.error.as_deref(), error.version),
            (TerminalStatus::Error, Some("boom"), 2)
        );
        let cleared = attach_default(&s, TerminalAttachStreamEvent::Cleared);
        // The erase text (16 units) replaces the retained buffer.
        assert_eq!(
            (
                cleared.output.retained_bytes,
                cleared.output.next_offset,
                cleared.output.reset_version,
                cleared.output.chunks.len()
            ),
            (16, 16, 1, 2)
        );
        assert_eq!(cleared.status, TerminalStatus::Running);
        assert_eq!(cleared.version, 2);

        let recovered = attach_default(&error, output_event("x"));
        assert_eq!(
            (
                recovered.output.retained_bytes,
                recovered.output.next_offset,
                recovered.output.reset_version,
                recovered.output.chunks.len()
            ),
            (6, 6, 1, 2)
        );
        assert_eq!(recovered.status, TerminalStatus::Error);
        assert_eq!(recovered.error, None);
        assert_eq!((recovered.version, recovered.lifecycle_version), (3, 0));

        let restarted = attach_default(
            &s,
            TerminalAttachStreamEvent::Restarted {
                snapshot: TerminalSessionSnapshot {
                    status: TerminalSessionStatus::Starting,
                    history: "again".to_string(),
                    updated_at: "2026-04-02T00:00:00.000Z".to_string(),
                    cols: None,
                    rows: None,
                    error: None,
                },
            },
        );
        assert_eq!(
            (
                restarted.output.retained_bytes,
                restarted.output.next_offset,
                restarted.output.reset_version,
                restarted.output.chunks.len()
            ),
            (5, 5, 2, 1)
        );
        assert_eq!(restarted.status, TerminalStatus::Starting);
        assert_eq!(restarted.error, None);
        assert_eq!(
            restarted.updated_at.as_deref(),
            Some("2026-04-02T00:00:00.000Z")
        );
        assert_eq!((restarted.version, restarted.lifecycle_version), (2, 1));

        let repeated = attach_default(&s, snapshot_event(base_snapshot()));
        assert_eq!(
            (
                repeated.output.retained_bytes,
                repeated.output.next_offset,
                repeated.output.reset_version,
                repeated.output.chunks.len()
            ),
            (5, 5, 2, 1)
        );
        assert_eq!(repeated.status, TerminalStatus::Running);
        assert_eq!((repeated.version, repeated.lifecycle_version), (2, 1));
        assert_ne!(repeated.output.generation, s.output.generation);

        let sized = attach_default(
            &s,
            TerminalAttachStreamEvent::Activity {
                cols: Some(80),
                rows: Some(24),
            },
        );
        assert_eq!(sized.grid, Some(TerminalGrid { cols: 80, rows: 24 }));
        assert_eq!(sized.version, 1);
        assert_eq!(
            attach_default(
                &sized,
                TerminalAttachStreamEvent::Activity {
                    cols: Some(80),
                    rows: None,
                }
            ),
            sized
        );
    }

    #[test]
    fn additional_combined_state_and_metadata_cases() {
        let s = attach_default(
            &EMPTY_TERMINAL_BUFFER_STATE,
            snapshot_event(base_snapshot()),
        );

        let mut running = summary(
            "thread-1",
            "term-1",
            TerminalSessionStatus::Exited,
            "Terminal 1",
        );
        running.updated_at = "2026-05-01T00:00:00.000Z".to_string();
        running.has_running_subprocess = true;
        let combined = combine_terminal_session_state(Some(&running), &EMPTY_TERMINAL_BUFFER_STATE);
        assert_eq!(combined.status, TerminalStatus::Exited);
        assert!(combined.has_running_subprocess);
        assert_eq!(
            combined.updated_at.as_deref(),
            Some("2026-05-01T00:00:00.000Z")
        );
        assert_eq!(combined.version, 0);
        let none_combined = combine_terminal_session_state(None, &EMPTY_TERMINAL_BUFFER_STATE);
        assert_eq!(none_combined.status, TerminalStatus::Closed);
        assert!(!none_combined.has_running_subprocess);
        assert_eq!(none_combined.updated_at, None);

        let with_updated = |updated: &str| {
            let mut value = summary(
                "thread-1",
                "term-1",
                TerminalSessionStatus::Running,
                "Terminal 1",
            );
            value.updated_at = updated.to_string();
            value
        };
        let older =
            combine_terminal_session_state(Some(&with_updated("2026-03-01T00:00:00.000Z")), &s);
        assert_eq!(older.updated_at.as_deref(), Some(UPDATED_AT));
        assert_eq!(older.status, TerminalStatus::Running);
        let newer =
            combine_terminal_session_state(Some(&with_updated("2026-05-01T00:00:00.000Z")), &s);
        assert_eq!(
            newer.updated_at.as_deref(),
            Some("2026-05-01T00:00:00.000Z")
        );
        let equal = combine_terminal_session_state(Some(&with_updated(UPDATED_AT)), &s);
        assert_eq!(equal.updated_at.as_deref(), Some(UPDATED_AT));
        let garbage_summary = combine_terminal_session_state(Some(&with_updated("garbage")), &s);
        assert_eq!(garbage_summary.updated_at.as_deref(), Some(UPDATED_AT));
        let garbage_buffer = TerminalBufferState {
            updated_at: Some("garbage".to_string()),
            ..s.clone()
        };
        let garbage_right = combine_terminal_session_state(
            Some(&with_updated("2026-05-01T00:00:00.000Z")),
            &garbage_buffer,
        );
        assert_eq!(garbage_right.updated_at.as_deref(), Some("garbage"));

        let a = summary("thread-1", "term-1", TerminalSessionStatus::Running, "A");
        let b = summary("thread-1", "term-2", TerminalSessionStatus::Running, "B");
        let c = summary("thread-2", "term-1", TerminalSessionStatus::Running, "C");
        let listed = apply_terminal_metadata_stream_event(
            &[],
            &TerminalMetadataStreamEvent::Snapshot {
                terminals: vec![a.clone(), b.clone()],
            },
        );
        let mut a2 = a.clone();
        a2.label = "A2".to_string();
        let upserted = apply_terminal_metadata_stream_event(
            &listed,
            &TerminalMetadataStreamEvent::Upsert { terminal: a2 },
        );
        let keys = |terminals: &[TerminalSummary]| -> Vec<(String, String)> {
            terminals
                .iter()
                .map(|t| (t.thread_id.clone(), t.terminal_id.clone()))
                .collect()
        };
        assert_eq!(
            keys(&upserted),
            vec![
                ("thread-1".to_string(), "term-2".to_string()),
                ("thread-1".to_string(), "term-1".to_string())
            ]
        );
        assert_eq!(upserted[1].label, "A2");
        let with_c = apply_terminal_metadata_stream_event(
            &upserted,
            &TerminalMetadataStreamEvent::Upsert {
                terminal: c.clone(),
            },
        );
        assert_eq!(
            keys(&with_c),
            vec![
                ("thread-1".to_string(), "term-2".to_string()),
                ("thread-1".to_string(), "term-1".to_string()),
                ("thread-2".to_string(), "term-1".to_string())
            ]
        );
        let removed = apply_terminal_metadata_stream_event(
            &with_c,
            &TerminalMetadataStreamEvent::Remove {
                thread_id: "thread-1".to_string(),
                terminal_id: "term-2".to_string(),
            },
        );
        assert_eq!(
            keys(&removed),
            vec![
                ("thread-1".to_string(), "term-1".to_string()),
                ("thread-2".to_string(), "term-1".to_string())
            ]
        );
        let unmatched = apply_terminal_metadata_stream_event(
            &removed,
            &TerminalMetadataStreamEvent::Remove {
                thread_id: "thread-9".to_string(),
                terminal_id: "term-1".to_string(),
            },
        );
        assert_eq!(unmatched, removed);
    }

    #[test]
    fn additional_selection_and_seed_cases() {
        let session = |terminal_id: &str, has_running_subprocess: bool| KnownTerminalSession {
            target: KnownTerminalSessionTarget {
                environment_id: "env-local".to_string(),
                thread_id: "thread-1".to_string(),
                terminal_id: terminal_id.to_string(),
            },
            state: TerminalSessionState {
                has_running_subprocess,
                ..EMPTY_TERMINAL_SESSION_STATE.clone()
            },
        };
        let sessions = [session("a", true), session("b", false), session("c", true)];
        assert_eq!(
            select_running_subprocess_terminal_ids(&sessions),
            ["a", "c"]
        );

        let first = next_terminal_attach_seed_state();
        let second = next_terminal_attach_seed_state();
        assert!(second.output.generation > first.output.generation);
    }
}
