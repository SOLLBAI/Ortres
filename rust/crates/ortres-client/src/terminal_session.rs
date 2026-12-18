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
