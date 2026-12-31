//! What the usage, context and last-request rows say (`ThreadDetailsUsage.tsx`,
//! `contextWindow.ts`, `inferencePresentation.ts`).

use ortres_client::store::{Row, VisibleRow};
use serde_json::Value;

use super::strings;
use crate::live::commands::offset_minutes;
use crate::screens::settings::archived::parse_iso_millis;
use crate::screens::snooze::iso_from_ms;

const MINUTE_MS: i64 = 60_000;
const DAY_MS: i64 = 86_400_000;
/// What a value that was not measured shows.
const MISSING: &str = "–";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Muted,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UsageRow {
    pub label: String,
    /// From 0 to 100; `None` has no bar.
    pub fill: Option<f64>,
    pub tone: Tone,
    /// A mark on the bar, from 0 to 100.
    pub tick: Option<f64>,
    pub value: String,
    pub name: String,
    pub lines: Vec<String>,
    pub opens_usage: bool,
}

pub fn ms(text: Option<&str>) -> Option<i64> {
    parse_iso_millis(text?).and_then(|ms| i64::try_from(ms).ok())
}

/// `formatDuration`
pub fn duration(ms: i64) -> String {
    let minutes = ms.max(0) / MINUTE_MS;
    let (days, hours) = (minutes / 1440, minutes % 1440 / 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {}m", minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

/// `formatUpcomingTimestamp` for a time that is still to come.
pub fn upcoming(at_ms: i64, now_ms: i64, twelve_hour: bool) -> String {
    let wall = at_ms + offset_minutes(at_ms) * MINUTE_MS;
    let today = (now_ms + offset_minutes(now_ms) * MINUTE_MS).div_euclid(DAY_MS);
    let minute = wall.rem_euclid(DAY_MS) / MINUTE_MS;
    let (hour, minute) = (minute / 60, minute % 60);
    let time = if twelve_hour {
        let half = if hour < 12 { "AM" } else { "PM" };
        format!("{}:{minute:02} {half}", (hour + 11) % 12 + 1)
    } else {
        format!("{hour:02}:{minute:02}")
    };
    match wall.div_euclid(DAY_MS) - today {
        0 => time,
        1 => strings::TOMORROW_AT.replace("{time}", &time),
        _ => {
            let date = iso_from_ms(wall);
            let part = |range: std::ops::Range<usize>| {
                date.get(range).unwrap_or_default().trim_start_matches('0')
            };
            format!("{}/{} {time}", part(5..7), part(8..10))
        }
    }
}

/// `limitsNotice`: why there are no windows to show.
pub fn limits_notice(limits: &Value) -> Option<String> {
    let unavailable = &limits["unavailable"];
    let own = unavailable["message"].as_str().map(str::to_owned);
    match unavailable["reason"].as_str() {
        Some("unsupported") => Some(own.unwrap_or_else(|| strings::NO_SUBSCRIPTION.to_owned())),
        Some("probeFailed") => Some(own.unwrap_or_else(|| strings::LIMITS_UNREADABLE.to_owned())),
        _ => limits["windows"]
            .as_array()
            .is_none_or(Vec::is_empty)
            .then(|| strings::NO_LIMITS.to_owned()),
    }
}

/// One row per limit window of `limits`, or one that says why there are none.
pub fn limit_rows(limits: &Value, now_ms: i64, twelve_hour: bool) -> Vec<UsageRow> {
    if let Some(notice) = limits_notice(limits) {
        return vec![UsageRow {
            label: strings::LIMITS.to_owned(),
            fill: None,
            tone: Tone::Muted,
            tick: None,
            value: strings::UNAVAILABLE.to_owned(),
            name: strings::UNAVAILABLE.to_owned(),
            lines: vec![notice, strings::OPEN_USAGE.to_owned()],
            opens_usage: true,
        }];
    }
    let windows = limits["windows"].as_array().into_iter().flatten();
    windows
        .map(|window| limit_row(window, now_ms, twelve_hour))
        .collect()
}

fn limit_row(window: &Value, now_ms: i64, twelve_hour: bool) -> UsageRow {
    let label = window["label"].as_str().unwrap_or_default();
    let used = window["usedPercent"].as_f64().unwrap_or_default();
    let left = (100. - used.clamp(0., 100.)).round();
    let resets_at = ms(window["resetsAt"].as_str());
    let elapsed = resets_at.and_then(|at| {
        let length = window["windowDurationMins"].as_f64()? * MINUTE_MS as f64;
        (length > 0.).then(|| ((length - (at - now_ms) as f64) / length).clamp(0., 1.))
    });
    let time_left = elapsed.map(|elapsed| ((1. - elapsed) * 100.).round());
    let mut lines = vec![
        strings::PERCENT_LEFT
            .replace("{label}", label)
            .replace("{left}", &left.to_string()),
    ];
    if let (Some(elapsed), Some(time_left)) = (elapsed, time_left) {
        let pace = match used - elapsed * 100. {
            gap if gap > 5. => strings::AHEAD,
            gap if gap < -5. => strings::UNDER,
            _ => strings::ON_PACE,
        };
        lines.push(
            strings::WINDOW_LEFT
                .replace("{pace}", pace)
                .replace("{left}", &time_left.to_string()),
        );
    }
    if let Some(at) = resets_at.filter(|at| *at > now_ms) {
        lines.push(
            strings::RESETS_IN
                .replace("{duration}", &duration(at - now_ms))
                .replace("{time}", &upcoming(at, now_ms, twelve_hour)),
        );
    }
    lines.push(strings::OPEN_USAGE.to_owned());
    UsageRow {
        label: label.to_owned(),
        fill: Some(left),
        tone: if left <= 10. {
            Tone::Error
        } else if left <= 20. {
            Tone::Warning
        } else {
            Tone::Normal
        },
        tick: time_left,
        value: format!("{left}%"),
        name: format!("{label}: {left}% left"),
        lines,
        opens_usage: true,
    }
}

/// How full the context of a thread is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ContextUse {
    pub used: f64,
    pub max: Option<f64>,
    pub compacts_at: Option<f64>,
}

/// `latestProviderTurnTokenUsage` with `deriveLatestContextWindowSnapshot`: the newest report of
/// the active provider thread, or of the compaction after it.
pub fn context_use(
    active: Option<&Row>,
    turns: &[Row],
    items: &[VisibleRow],
) -> Option<ContextUse> {
    let is_active = |id: Option<&str>| active.is_none_or(|active| id == Some(active.id()));
    let report = turns
        .iter()
        .filter(|turn| is_active(turn.str("providerThreadId")))
        .filter_map(|turn| turn.get("tokenUsage").filter(|usage| usage.is_object()))
        .max_by_key(|usage| ms(usage["updatedAt"].as_str()));
    let kept = active.and_then(|active| {
        let usage = active.get("contextUsage")?;
        usage
            .is_object()
            .then_some((usage, active.str("updatedAt")))
    });
    let usage = report
        .map(|usage| (usage, usage["updatedAt"].as_str()))
        .or(kept);
    let compaction = items.iter().map(|row| &row.item).rfind(|item| {
        item.str("type") == Some("compaction")
            && item.str("status") == Some("completed")
            && (item.str("providerThreadId").is_none() || is_active(item.str("providerThreadId")))
    });
    if let Some(item) = compaction {
        let at = ms(item.str("completedAt").or_else(|| item.str("updatedAt")));
        if usage.is_none_or(|(_, reported)| at > ms(reported)) {
            return Some(ContextUse {
                used: item.get("afterTokenCount")?.as_f64()?,
                max: usage.and_then(|(usage, _)| usage["maxTokens"].as_f64()),
                compacts_at: None,
            });
        }
    }
    let (usage, _) = usage?;
    Some(ContextUse {
        used: usage["usedTokens"].as_f64()?.max(0.),
        max: usage["maxTokens"].as_f64(),
        compacts_at: usage["autoCompactThreshold"].as_f64(),
    })
}

pub fn grouped(value: f64) -> String {
    let digits = format!("{value:.0}");
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

fn trimmed(value: f64, digits: usize) -> String {
    let text = format!("{value:.digits$}");
    match text.split_once('.') {
        Some((whole, rest)) if rest.bytes().all(|byte| byte == b'0') => whole.to_owned(),
        _ => text,
    }
}

/// `formatContextWindowTokens`
pub fn context_tokens(value: f64) -> String {
    if value < 1_000. {
        format!("{value:.0}")
    } else if value < 10_000. {
        format!("{}k", trimmed(value / 1_000., 1))
    } else if value < 999_500. {
        format!("{:.0}k", value / 1_000.)
    } else {
        format!("{}m", trimmed(value / 1_000_000., 1))
    }
}

pub fn context_row(usage: ContextUse) -> UsageRow {
    let max = usage.max.filter(|max| *max > 0.);
    let used = max.map(|max| (usage.used / max * 100.).clamp(0., 100.).round());
    let threshold = usage.compacts_at.filter(|at| *at > 0.);
    let short = context_tokens(usage.used);
    let mut lines = vec![match used {
        Some(used) => strings::CONTEXT_PERCENT.replace("{used}", &used.to_string()),
        None => strings::CONTEXT_TOKENS.replace("{used}", &short),
    }];
    if let Some(max) = max {
        lines.push(
            strings::TOKENS_OF
                .replace("{used}", &grouped(usage.used))
                .replace("{max}", &grouped(max)),
        );
    }
    if let Some(at) = threshold {
        lines.push(strings::COMPACTS_AT.replace("{tokens}", &grouped(at)));
    }
    UsageRow {
        label: strings::CONTEXT.to_owned(),
        fill: used,
        tone: match used {
            Some(used) if used >= 90. => Tone::Error,
            Some(used) if used >= 80. => Tone::Warning,
            _ => Tone::Muted,
        },
        tick: max
            .zip(threshold)
            .and_then(|(max, at)| (at < max).then_some(at / max * 100.)),
        value: match max {
            Some(max) => format!("{short} / {}", context_tokens(max)),
            None => short,
        },
        name: lines.first().cloned().unwrap_or_default(),
        lines,
        opens_usage: false,
    }
}

/// `formatTokens`
fn usage_tokens(value: f64) -> String {
    if value.round() < 1_000. {
        return format!("{value:.0}");
    }
    let mut scaled = value;
    let mut text = String::new();
    // The unit is chosen after rounding, so 999,999 reads 1M rather than 1000K.
    for unit in ["K", "M", "B", "T"] {
        scaled /= 1_000.;
        let digits = match scaled {
            scaled if scaled >= 100. => 0,
            scaled if scaled >= 10. => 1,
            _ => 2,
        };
        let number = trimmed(scaled, digits);
        text = format!("{number}{unit}");
        if number.parse::<f64>().is_ok_and(|number| number < 1_000.) {
            break;
        }
    }
    text
}

fn seconds(value: &Value) -> String {
    value.as_f64().map_or(MISSING.to_owned(), |ms| {
        let seconds = ms / 1_000.;
        let digits = match seconds {
            seconds if seconds < 0.1 => 2,
            seconds if seconds < 10. => 1,
            _ => 0,
        };
        format!("{seconds:.digits$} s")
    })
}

/// The row of `server.getThreadInferenceRequest`'s `last`.
pub fn last_request_row(last: &Value, server_name: impl Fn(&str) -> String) -> UsageRow {
    let prompt = last["promptTokens"].as_f64();
    let tokens = prompt.map_or(MISSING.to_owned(), usage_tokens);
    let cached = prompt
        .filter(|prompt| *prompt > 0.)
        .zip(last["cachedPromptTokens"].as_f64())
        .map(|(prompt, cached)| match (cached / prompt).min(1.) * 100. {
            percent if percent > 0. && percent < 1. => "<1%".to_owned(),
            percent => format!("{percent:.0}%"),
        });
    let ttft = seconds(&last["ttftMs"]);
    let rate = last["decodeTokensPerSecond"]
        .as_f64()
        .map_or(MISSING.to_owned(), |rate| {
            let digits = usize::from(rate < 10.);
            format!("{rate:.digits$} tok/s")
        });
    let summary = format!(
        "Last request: {tokens} prompt tokens ({} cached) · TTFT {ttft} · {rate} · waited {}",
        cached.as_deref().unwrap_or(MISSING),
        seconds(&last["queueWaitMs"]),
    );
    let name = |key: &str| last[key].as_str().map(&server_name);
    let mut served = format!("Served by {}", name("serverId").unwrap_or_default());
    if let Some(from) = name("fallbackFrom") {
        served.push_str(&format!(" (fallback from {from})"));
    }
    let model = last["model"].as_str().unwrap_or_default();
    let mut lines = vec![summary.clone(), format!("{model} · {served}")];
    if last["staticPrefixChanged"] == Value::Bool(true) {
        lines.push("Instructions or tools changed since the previous request".to_owned());
    }
    if last["serverChanged"] == Value::Bool(true) {
        lines.push("Different server than the previous request".to_owned());
    }
    lines.push(strings::MEASURED.to_owned());
    let mut value = vec![format!("{tokens} prompt")];
    value.extend(cached.map(|cached| format!("cached {cached}")));
    value.push(format!("TTFT {ttft}"));
    UsageRow {
        label: strings::LAST_REQUEST.to_owned(),
        fill: None,
        tone: Tone::Muted,
        tick: None,
        value: value.join(" · "),
        name: summary,
        lines,
        opens_usage: false,
    }
}
