//! Subagent elapsed time and duration formatting, ported from
//! `packages/shared/src/orchestrationTiming.ts` and the `isOrchestrationV2WorkActive` contract
//! helper.

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

pub fn is_orchestration_v2_work_active(status: &str) -> bool {
    matches!(status, "pending" | "running" | "waiting")
}

pub fn parse_time_ms(text: &str) -> Option<i64> {
    // Date.parse accepts more shapes than RFC 3339; the server only writes toISOString() texts.
    let parsed = OffsetDateTime::parse(text, &Rfc3339).ok()?;
    i64::try_from(parsed.unix_timestamp_nanos() / 1_000_000).ok()
}

/// `deriveSubagentElapsedMs`. `status` is an `OrchestrationV2Subagent` status string; times
/// are ISO-8601 texts.
pub fn derive_subagent_elapsed_ms(
    status: &str,
    started_at: Option<&str>,
    completed_at: Option<&str>,
    now_ms: i64,
) -> Option<i64> {
    let started_at = started_at?;
    let end = if is_orchestration_v2_work_active(status) {
        now_ms
    } else {
        parse_time_ms(completed_at?)?
    };
    let start = parse_time_ms(started_at)?;
    Some(end.saturating_sub(start).max(0))
}

/// `Math.round(x)` for finite non-negative `x`.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

pub fn format_duration(duration_ms: f64) -> String {
    if !duration_ms.is_finite() || duration_ms < 0.0 {
        return "0ms".to_string();
    }
    if duration_ms < 1_000.0 {
        return format!("{}ms", js_round(duration_ms).max(1.0) as i64);
    }
    if duration_ms < 10_000.0 {
        let value = js_round(duration_ms / 100.0) / 10.0;
        return format!("{value}s");
    }
    let total_seconds = js_round(duration_ms / 1_000.0);
    // Choose the unit after rounding so 59.5 seconds never renders as "60s".
    if total_seconds < 60.0 {
        return format!("{}s", total_seconds as i64);
    }
    let hours = (total_seconds / 3_600.0).floor();
    let minutes = ((total_seconds % 3_600.0) / 60.0).floor();
    let seconds = total_seconds % 60.0;
    let mut parts: Vec<String> = Vec::new();
    if hours > 0.0 {
        parts.push(format!("{}h", hours as i64));
    }
    if minutes > 0.0 {
        parts.push(format!("{}m", minutes as i64));
    }
    if seconds > 0.0 || minutes > 0.0 {
        parts.push(format!("{}s", seconds as i64));
    }
    parts.join(" ")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::{derive_subagent_elapsed_ms, format_duration, is_orchestration_v2_work_active};

    type ElapsedCase<'a> = (&'a str, Option<&'a str>, Option<&'a str>, Option<i64>);

    #[test]
    fn is_work_active_for_pending_running_and_waiting_only() {
        assert!(is_orchestration_v2_work_active("pending"));
        assert!(is_orchestration_v2_work_active("running"));
        assert!(is_orchestration_v2_work_active("waiting"));
        for status in ["completed", "failed", "interrupted", "cancelled", ""] {
            assert!(
                !is_orchestration_v2_work_active(status),
                "status {status:?}"
            );
        }
    }

    #[test]
    fn format_duration_cases() {
        let cases: [(f64, &str); 23] = [
            (-1.0, "0ms"),
            (f64::NAN, "0ms"),
            (f64::INFINITY, "0ms"),
            (0.0, "1ms"),
            (0.5, "1ms"),
            (1.5, "2ms"),
            (999.4, "999ms"),
            (999.5, "1000ms"),
            (1000.0, "1s"),
            (1234.0, "1.2s"),
            (1250.0, "1.3s"),
            (9949.0, "9.9s"),
            (9950.0, "10s"),
            (10000.0, "10s"),
            (59499.0, "59s"),
            (59500.0, "1m 0s"),
            (61000.0, "1m 1s"),
            (120000.0, "2m 0s"),
            (3599999.0, "1h"),
            (3600000.0, "1h"),
            (3661000.0, "1h 1m 1s"),
            (86400000.0, "24h"),
            (90061000.0, "25h 1m 1s"),
        ];
        for (ms, expected) in cases {
            assert_eq!(format_duration(ms), expected, "ms {ms}");
        }
    }

    #[test]
    fn derive_subagent_elapsed_ms_cases() {
        let now_ms = 1_767_226_200_000_i64;
        let cases: [ElapsedCase<'_>; 11] = [
            ("running", Some("2026-01-01T00:00:00Z"), None, Some(600_000)),
            (
                "completed",
                Some("2026-01-01T00:00:00Z"),
                Some("2026-01-01T00:01:30.500Z"),
                Some(90_500),
            ),
            ("completed", Some("2026-01-01T00:00:00Z"), None, None),
            ("running", None, None, None),
            (
                "failed",
                Some("2026-01-01T00:05:00Z"),
                Some("2026-01-01T00:00:00Z"),
                Some(0),
            ),
            ("completed", Some("bad"), Some("2026-01-01T00:00:00Z"), None),
            (
                "pending",
                Some("2026-01-01T00:00:00Z"),
                Some("2026-01-01T00:00:01Z"),
                Some(600_000),
            ),
            (
                "waiting",
                Some("2026-01-01T00:00:00.000Z"),
                None,
                Some(600_000),
            ),
            (
                "completed",
                Some("2026-01-01T07:00:00+07:00"),
                Some("2026-01-01T00:00:01.25Z"),
                Some(1_250),
            ),
            (
                "completed",
                Some("2026-01-01T00:00:00Z"),
                Some("2026-01-01T00:00:01.25+00:00"),
                Some(1_250),
            ),
            (
                "interrupted",
                Some("2026-01-01T00:00:00Z"),
                Some("2026-01-01T00:00:02Z"),
                Some(2_000),
            ),
        ];
        for (status, started_at, completed_at, expected) in cases {
            assert_eq!(
                derive_subagent_elapsed_ms(status, started_at, completed_at, now_ms),
                expected,
                "status {status:?}, started {started_at:?}, completed {completed_at:?}"
            );
        }
    }
}
