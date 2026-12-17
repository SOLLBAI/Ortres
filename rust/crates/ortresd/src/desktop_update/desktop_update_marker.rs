#![allow(dead_code)]

//! Desktop update marker helpers ported from
//! `apps/server/src/desktopUpdate/DesktopUpdateMarker.ts`.

use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

const DESKTOP_UPDATE_IN_PROGRESS_TTL_MS: f64 = 60_000.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UpdateMarker {
    pub started_at: f64,
    pub expires_at: f64,
}

fn js_number(value: f64) -> Value {
    if !value.is_finite() {
        return Value::Null;
    }
    if value.fract() == 0.0 && (-9_007_199_254_740_992.0..=9_007_199_254_740_992.0).contains(&value)
    {
        return Value::from(value as i64);
    }
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

pub fn encode_update_marker(marker: &UpdateMarker) -> String {
    let mut map = Map::new();
    map.insert("startedAt".to_owned(), js_number(marker.started_at));
    map.insert("expiresAt".to_owned(), js_number(marker.expires_at));
    serde_json::to_string(&Value::Object(map)).unwrap_or_default()
}

fn decode_update_marker(contents: &str) -> Option<UpdateMarker> {
    let value: Value = serde_json::from_str(contents).ok()?;
    let object = value.as_object()?;
    Some(UpdateMarker {
        started_at: object.get("startedAt")?.as_f64()?,
        expires_at: object.get("expiresAt")?.as_f64()?,
    })
}

fn current_time_millis() -> io::Result<f64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as f64)
        .map_err(io::Error::other)
}

/// `publish`: writes `startedAt`/`expiresAt` and renames the temporary file into place.
pub fn publish(marker_file: &str) -> io::Result<()> {
    let started_at = current_time_millis()?;
    let contents = encode_update_marker(&UpdateMarker {
        started_at,
        expires_at: started_at + DESKTOP_UPDATE_IN_PROGRESS_TTL_MS,
    });
    let temporary = format!("{marker_file}.tmp");
    std::fs::write(&temporary, contents)?;
    std::fs::rename(temporary, marker_file)
}

fn remaining_from_marker(marker: UpdateMarker, now: f64) -> Option<f64> {
    if marker.started_at.is_finite()
        && marker.expires_at.is_finite()
        && marker.started_at <= now
        && marker.expires_at > now
        && marker.expires_at > marker.started_at
    {
        Some((marker.expires_at - now).min(DESKTOP_UPDATE_IN_PROGRESS_TTL_MS))
    } else {
        None
    }
}

fn remaining_wait_with(
    read_marker: impl FnOnce() -> Option<String>,
    current_time_millis: impl FnOnce() -> f64,
) -> Option<f64> {
    let marker = read_marker().and_then(|contents| decode_update_marker(&contents));
    // Sampled after the read so a marker published mid-read is not seen as future-dated.
    let now = current_time_millis();
    marker.and_then(|marker| remaining_from_marker(marker, now))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopUpdateMarker;

impl DesktopUpdateMarker {
    /// Remaining SSH launch wait in ms, capped at this build's TTL.
    pub fn remaining_wait(&self, marker_file: &str) -> Option<f64> {
        remaining_wait_with(
            || std::fs::read_to_string(marker_file).ok(),
            || current_time_millis().unwrap_or(f64::NAN),
        )
    }
}

pub fn make() -> DesktopUpdateMarker {
    DesktopUpdateMarker
}

pub fn layer() -> DesktopUpdateMarker {
    make()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::cell::Cell;

    use pretty_assertions::assert_eq;

    use super::*;

    fn remaining_wait(contents: &str, now: f64) -> Option<f64> {
        remaining_wait_with(|| Some(contents.to_owned()), || now)
    }

    #[test]
    fn fresh() {
        assert_eq!(
            remaining_wait(r#"{"startedAt":0,"expiresAt":60000}"#, 0.0),
            Some(60000.0)
        );
    }

    #[test]
    fn partly_elapsed() {
        assert_eq!(
            remaining_wait(r#"{"startedAt":0,"expiresAt":60000}"#, 8000.0),
            Some(52000.0)
        );
    }

    #[test]
    fn expired() {
        assert_eq!(
            remaining_wait(r#"{"startedAt":0,"expiresAt":60000}"#, 60000.0),
            None
        );
    }

    #[test]
    fn future() {
        assert_eq!(
            remaining_wait(r#"{"startedAt":1000,"expiresAt":61000}"#, 0.0),
            None
        );
    }

    #[test]
    fn long_host_ttl() {
        assert_eq!(
            remaining_wait(r#"{"startedAt":0,"expiresAt":600000}"#, 0.0),
            Some(60000.0)
        );
    }

    #[test]
    fn reversed() {
        assert_eq!(
            remaining_wait(r#"{"startedAt":1000,"expiresAt":0}"#, 0.0),
            None
        );
    }

    #[test]
    fn missing_fields() {
        assert_eq!(remaining_wait("{}", 0.0), None);
    }

    #[test]
    fn malformed() {
        assert_eq!(remaining_wait("not json", 0.0), None);
    }

    #[test]
    fn honours_a_marker_published_while_it_is_being_read() {
        let now = Cell::new(0.0);
        let remaining = remaining_wait_with(
            || {
                now.set(1000.0);
                Some(r#"{"startedAt":1000,"expiresAt":61000}"#.to_owned())
            },
            || now.get(),
        );
        assert_eq!(remaining, Some(60000.0));
    }

    #[test]
    fn a_missing_marker_allows_launch() {
        assert_eq!(remaining_wait_with(|| None, || 0.0), None);
    }
}
