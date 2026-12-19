#![allow(dead_code)]

//! Port of `apps/server/src/workflows/options.ts`: duration input parsing and strict option
//! checking for workflow files.

use std::time::Duration;

use serde_json::Value;

fn json_stringify(input: &Value) -> String {
    serde_json::to_string(input).unwrap_or_else(|_| "null".to_owned())
}

fn unreadable(what: &str, input: &Value) -> String {
    format!(
        "{what} cannot read {} as a duration. Write one such as \"5 minutes\".",
        json_stringify(input)
    )
}

fn unit_seconds(unit: &str) -> Option<f64> {
    match unit.to_ascii_lowercase().as_str() {
        "nano" | "nanos" => Some(1e-9),
        "micro" | "micros" => Some(1e-6),
        "milli" | "millis" => Some(1e-3),
        "second" | "seconds" => Some(1.0),
        "minute" | "minutes" => Some(60.0),
        "hour" | "hours" => Some(3600.0),
        "day" | "days" => Some(86_400.0),
        "week" | "weeks" => Some(604_800.0),
        _ => None,
    }
}

fn parse_duration_input(input: &Value) -> Option<Duration> {
    match input {
        Value::Number(number) => {
            let millis = number.as_f64()?;
            if !millis.is_finite() || millis < 0.0 {
                return None;
            }
            Duration::try_from_secs_f64(millis / 1000.0).ok()
        }
        Value::String(text) => {
            let trimmed = text.trim();
            let number_end = trimmed
                .char_indices()
                .find(|(_, character)| character.is_ascii_alphabetic() || character.is_whitespace())
                .map_or(trimmed.len(), |(index, _)| index);
            let number_text = trimmed.get(..number_end)?;
            if number_text.is_empty() {
                return None;
            }
            let value = number_text.parse::<f64>().ok()?;
            if !value.is_finite() || value < 0.0 {
                return None;
            }
            let unit = trimmed.get(number_end..)?.trim();
            let seconds = value * unit_seconds(unit)?;
            Duration::try_from_secs_f64(seconds).ok()
        }
        _ => None,
    }
}

/// `durationOf`: parses a duration input or errors with the value and a readable example.
pub fn duration_of(what: &str, input: &Value) -> Result<Duration, String> {
    match parse_duration_input(input) {
        Some(duration) => Ok(duration),
        None => Err(unreadable(what, input)),
    }
}

fn listed(keys: &[String]) -> String {
    keys.iter()
        .map(|key| format!("`{key}`"))
        .collect::<Vec<String>>()
        .join(", ")
}

/// `checkOptions`: refuses an option name the call does not take.
pub fn check_options(what: &str, options: Option<&Value>, allowed: &[&str]) -> Result<(), String> {
    let Some(options) = options else {
        return Ok(());
    };
    if options.is_null() {
        return Ok(());
    }
    let Value::Object(object) = options else {
        return Ok(());
    };
    let unknown: Vec<String> = object
        .keys()
        .filter(|key| !allowed.contains(&key.as_str()))
        .cloned()
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let allowed_owned: Vec<String> = allowed.iter().map(|key| (*key).to_owned()).collect();
    Err(format!(
        "{what} does not take {}. It takes {}.",
        listed(&unknown),
        listed(&allowed_owned)
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn parses_every_duration_unit_and_numbers() {
        let cases: [(&Value, Duration); 11] = [
            (&json!("5 minutes"), Duration::from_secs(300)),
            (&json!("1 second"), Duration::from_secs(1)),
            (&json!("2 seconds"), Duration::from_secs(2)),
            (&json!("500 millis"), Duration::from_millis(500)),
            (&json!("1.5 hours"), Duration::from_secs(5400)),
            (&json!("50 micros"), Duration::from_micros(50)),
            (&json!("100 nanos"), Duration::from_nanos(100)),
            (&json!("1 day"), Duration::from_secs(86_400)),
            (&json!("2 weeks"), Duration::from_secs(1_209_600)),
            (&json!(1_500), Duration::from_millis(1_500)),
            (&json!(0), Duration::from_millis(0)),
        ];
        for (input, expected) in cases {
            assert_eq!(duration_of("every", input).unwrap(), expected, "{input}");
        }
    }

    #[test]
    fn rejects_unreadable_durations_with_the_exact_message() {
        for (input, rendered) in [
            (json!("soon"), "\"soon\""),
            (json!(""), "\"\""),
            (json!("-5 minutes"), "\"-5 minutes\""),
            (json!(-1), "-1"),
            (json!(null), "null"),
            (json!(true), "true"),
            (json!({"a": 1}), "{\"a\":1}"),
            (json!([]), "[]"),
        ] {
            assert_eq!(
                duration_of("every(\"soon\")", &input).unwrap_err(),
                format!(
                    "every(\"soon\") cannot read {rendered} as a duration. Write one such as \"5 minutes\"."
                ),
                "{input}"
            );
        }
    }

    #[test]
    fn accepts_missing_or_known_options_only() {
        let options = json!({"until": "merged", "timeout": "5 minutes"});
        assert_eq!(
            check_options("pullRequests.wait", None, &["until", "timeout"]),
            Ok(())
        );
        assert_eq!(
            check_options(
                "pullRequests.wait",
                Some(&Value::Null),
                &["until", "timeout"]
            ),
            Ok(())
        );
        assert_eq!(
            check_options("pullRequests.wait", Some(&options), &["until", "timeout"]),
            Ok(())
        );
    }

    #[test]
    fn refuses_unknown_options_in_order_and_lists_allowed() {
        let options = json!({"until": "merged", "mergeMethod": "squash", "limit": 5});
        assert_eq!(
            check_options(
                "pullRequests.wait(\"review\")",
                Some(&options),
                &["until", "timeout"]
            ),
            Err(
                "pullRequests.wait(\"review\") does not take `mergeMethod`, `limit`. It takes `until`, `timeout`."
                    .to_owned()
            )
        );
        assert_eq!(
            check_options("start", Some(&json!({"extra": 1})), &[]),
            Err("start does not take `extra`. It takes .".to_owned())
        );
    }
}
