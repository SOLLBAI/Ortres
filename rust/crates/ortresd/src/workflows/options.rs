#![allow(dead_code)]

//! Port of `apps/server/src/workflows/options.ts`: duration input parsing and strict option
//! checking for workflow files.

use std::time::Duration;

use ortres_shared::js_json;
use ortres_shared::js_text::{is_js_space, js_trim};
use serde_json::{Map, Value};

fn json_stringify(input: &Value) -> String {
    js_json::stringify(input).unwrap_or_else(|_| "null".to_owned())
}

fn unreadable(what: &str, input: &Value) -> String {
    format!(
        "{what} cannot read {} as a duration. Write one such as \"5 minutes\".",
        json_stringify(input)
    )
}

/// `String(value)` for any number.
pub fn number_text(value: f64) -> String {
    if value.is_finite() {
        js_json::number_text(value)
    } else if value.is_nan() {
        "NaN".to_owned()
    } else if value > 0.0 {
        "Infinity".to_owned()
    } else {
        "-Infinity".to_owned()
    }
}

/// `String(value)`.
pub fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number_text(number.as_f64().unwrap_or(f64::NAN)),
        Value::String(text) => text.clone(),
        Value::Array(items) => (items.iter())
            .map(|item| match item {
                Value::Null => String::new(),
                item => js_string(item),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

/// `Number(text)`.
fn text_number(text: &str) -> f64 {
    let text = js_trim(text);
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        let head = text.get(..2);
        if head.is_some_and(|head| head.eq_ignore_ascii_case(prefix)) {
            let digits = text.get(2..).unwrap_or_default();
            let number = digits.chars().try_fold(0.0, |number, digit| {
                Some(number * f64::from(radix) + f64::from(digit.to_digit(radix)?))
            });
            return number.filter(|_| !digits.is_empty()).unwrap_or(f64::NAN);
        }
    }
    match text {
        "" => 0.0,
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        // Rust also reads `inf` and `nan`, which JavaScript does not.
        _ if text.chars().all(|c| "0123456789+-.eE".contains(c)) => {
            text.parse().unwrap_or(f64::NAN)
        }
        _ => f64::NAN,
    }
}

/// `Number(value)`.
fn to_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::Object(_) => f64::NAN,
        Value::String(_) | Value::Array(_) => text_number(&js_string(value)),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Whether `+` with this writes the two side by side instead of adding them.
fn joins(value: &Value) -> bool {
    matches!(value, Value::String(_) | Value::Array(_) | Value::Object(_))
}

const NANOS_PER_MILLI: i128 = 1_000_000;

/// The fields of an object input, the largest first, as TypeScript adds them.
const UNITS: [(&str, i128); 8] = [
    ("weeks", 604_800_000 * NANOS_PER_MILLI),
    ("days", 86_400_000 * NANOS_PER_MILLI),
    ("hours", 3_600_000 * NANOS_PER_MILLI),
    ("minutes", 60_000 * NANOS_PER_MILLI),
    ("seconds", 1_000 * NANOS_PER_MILLI),
    ("milliseconds", NANOS_PER_MILLI),
    ("microseconds", 1_000),
    ("nanoseconds", 1),
];

fn unit_nanos(unit: &str) -> Option<i128> {
    match unit {
        "nano" | "nanos" => Some(1),
        "micro" | "micros" => Some(1_000),
        "milli" | "millis" => Some(NANOS_PER_MILLI),
        "second" | "seconds" => Some(1_000 * NANOS_PER_MILLI),
        "minute" | "minutes" => Some(60_000 * NANOS_PER_MILLI),
        "hour" | "hours" => Some(3_600_000 * NANOS_PER_MILLI),
        "day" | "days" => Some(86_400_000 * NANOS_PER_MILLI),
        "week" | "weeks" => Some(604_800_000 * NANOS_PER_MILLI),
        _ => None,
    }
}

fn nanos_millis(nanos: i128) -> f64 {
    nanos as f64 / 1e6
}

/// `toMillis` of `Duration.millis`, which keeps a fraction as whole nanoseconds.
fn whole_nanos_millis(millis: f64) -> f64 {
    if millis.is_nan() {
        0.0
    } else if millis.fract() == 0.0 || millis.is_infinite() {
        millis
    } else {
        (millis * 1e6).round() / 1e6
    }
}

/// `"1.5 hours"`: `/^(-?\d+(?:\.\d+)?)\s+(nanos?|…|weeks?)$/`, counted exactly.
fn text_millis(text: &str) -> Option<f64> {
    match text {
        "Infinity" => return Some(f64::INFINITY),
        "-Infinity" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    let (number, unit) = text.split_once(is_js_space)?;
    let unit = unit_nanos(unit.trim_start_matches(is_js_space))?;
    let (sign, number) = match number.strip_prefix('-') {
        Some(number) => (-1, number),
        None => (1, number),
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, "0"));
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(whole) || !digits(fraction) {
        return None;
    }
    // Digits alone fail to parse only when there are too many of them.
    let whole = whole.parse::<i128>().unwrap_or(i128::MAX);
    // Long multiplication from the last digit: exact however many digits there are.
    let (mut part, mut tenths) = (0, 0);
    for digit in fraction.bytes().rev() {
        let column = i128::from(digit - b'0') * unit + part;
        (part, tenths) = (column / 10, column % 10);
    }
    let part = part + i128::from(tenths >= 5);
    Some(nanos_millis(
        sign * whole.saturating_mul(unit).saturating_add(part),
    ))
}

/// `[seconds, nanos]`.
fn pair_millis(seconds: &Value, nanos: &Value) -> Option<f64> {
    let (seconds, nanos) = (seconds.as_f64()?, nanos.as_f64()?);
    let sum = seconds * 1e9 + nanos;
    Some(if !sum.is_finite() {
        sum
    } else if seconds.fract() == 0.0 && nanos.fract() == 0.0 {
        let whole = (seconds as i128).saturating_mul(1_000 * NANOS_PER_MILLI);
        nanos_millis(whole.saturating_add(nanos as i128))
    } else {
        sum.round() / 1e6
    })
}

/// `sumObjectNanos`: nothing unless every field given is a whole number.
fn exact_nanos(parts: &Map<String, Value>) -> Option<i128> {
    UNITS.iter().try_fold(0_i128, |sum, (key, unit)| {
        let Some(value) = parts.get(*key).filter(|value| truthy(value)) else {
            return Some(sum);
        };
        let count = value.as_f64().filter(|count| count.fract() == 0.0)?;
        Some(sum.saturating_add((count as i128).saturating_mul(*unit)))
    })
}

/// `{ hours: 1, minutes: 30 }`. A workflow file is not type-checked, and TypeScript does sums with
/// whatever a field holds: `{ hours: "2" }` is two hours, `{ a: 1 }` no time at all, and a text of
/// `milliseconds` is written after the sum instead of added to it.
fn object_millis(parts: &Map<String, Value>) -> Option<f64> {
    let given = |key: &str| parts.get(key).filter(|value| truthy(value));
    let mut millis = 0.0;
    for (key, unit) in UNITS.iter().take(5) {
        if let Some(value) = given(key) {
            millis += to_number(value) * nanos_millis(*unit);
        }
    }
    let mut joined = None;
    match given("milliseconds") {
        Some(value) if joins(value) => {
            joined = Some(format!("{}{}", number_text(millis), js_string(value)));
        }
        Some(value) => millis += to_number(value),
        None => {}
    }
    // A duration TypeScript makes of a text holds it as its nanoseconds. It throws when the text
    // is no number, at the first use.
    let of_text = |text: &str| Some(text_number(text) / 1e6).filter(|millis| millis.is_finite());
    if given("microseconds").is_none() && given("nanoseconds").is_none() {
        if let Some(text) = joined {
            return of_text(&text);
        }
        return Some(match exact_nanos(parts) {
            Some(exact) if millis.is_finite() => nanos_millis(exact),
            _ => whole_nanos_millis(millis),
        });
    }
    let millis = joined.as_deref().map_or(millis, text_number);
    let mut nanos = millis * 1e6 + parts.get("microseconds").map_or(0.0, to_number) * 1e3;
    match parts.get("nanoseconds") {
        Some(value) if joins(value) => {
            return of_text(&format!("{}{}", number_text(nanos), js_string(value)));
        }
        Some(value) => nanos += to_number(value),
        None => {}
    }
    Some(match exact_nanos(parts) {
        Some(exact) if nanos.is_finite() => nanos_millis(exact),
        _ if nanos.is_nan() => 0.0,
        _ => nanos.round() / 1e6,
    })
}

/// `Duration.toMillis(Duration.fromInput(input))`, of what JSON can hold.
fn parse_duration_input(input: &Value) -> Option<f64> {
    match input {
        Value::Number(millis) => millis.as_f64().map(whole_nanos_millis),
        Value::String(text) => text_millis(text),
        Value::Array(items) => match items.as_slice() {
            [seconds, nanos] => pair_millis(seconds, nanos),
            _ => None,
        },
        Value::Object(parts) => object_millis(parts),
        Value::Null | Value::Bool(_) => None,
    }
}

/// `durationOf`: the milliseconds of a duration input, or an error with the value and a readable
/// example. As in TypeScript they may be negative, a fraction or infinite.
pub fn duration_of(what: &str, input: &Value) -> Result<f64, String> {
    // The fields of a duration object, largest first. Effect skips a field it does not know, so
    // `{ minute: 5 }` would read as no time at all.
    const DURATION_FIELDS: [&str; 8] = [
        "weeks",
        "days",
        "hours",
        "minutes",
        "seconds",
        "milliseconds",
        "microseconds",
        "nanoseconds",
    ];
    if let Value::Object(object) = input {
        check_options(what, Some(input), &DURATION_FIELDS)?;
        if object.is_empty() {
            let allowed: Vec<String> = DURATION_FIELDS
                .iter()
                .map(|key| (*key).to_owned())
                .collect();
            return Err(format!(
                "{what} does not name a duration unit. It takes {}.",
                listed(&allowed)
            ));
        }
    }
    parse_duration_input(input).ok_or_else(|| unreadable(what, input))
}

/// How long to wait for so many milliseconds: a time below zero is over at once.
pub fn wait_of(millis: f64) -> Duration {
    Duration::try_from_secs_f64(millis.max(0.0) / 1000.0).unwrap_or(Duration::MAX)
}

/// The last instant an ISO date can name, for a duration with no end.
pub const FAR_FUTURE_ISO: &str = "9999-12-31T23:59:59.999Z";
const FAR_FUTURE_MS: f64 = 253_402_300_799_999.0;

/// `DateTime.formatIso(DateTime.addDuration(now, millis))`, `None` where that throws.
/// An infinite or overflowing duration ends at the farthest represented date; a negative
/// infinite one is already over.
pub fn format_iso_after(now: i64, millis: f64) -> Option<String> {
    if millis.is_nan() {
        return None;
    }
    if millis == f64::NEG_INFINITY {
        return crate::iso::format(now as f64);
    }
    if millis == f64::INFINITY {
        return Some(FAR_FUTURE_ISO.to_owned());
    }
    let at = (now as f64 + millis).trunc();
    if !at.is_finite() || at > FAR_FUTURE_MS {
        return Some(FAR_FUTURE_ISO.to_owned());
    }
    // TypeScript also writes a date before 1970; no store here does, and either way it is past.
    crate::iso::format(at.max(0.0))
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

    /// Each input, as JSON, beside what `Duration.toMillis(Duration.fromInput(input))` gave for it in
    /// the `effect` of apps/server; `refused` where either of the two fails.
    const READ: &[(&str, &str)] = &[
        (r#""5 minutes""#, "300000"),
        (r#""1 second""#, "1000"),
        (r#""2 seconds""#, "2000"),
        (r#""500 millis""#, "500"),
        (r#""1 milli""#, "1"),
        (r#""50 micros""#, "0.05"),
        (r#""1 micro""#, "0.001"),
        (r#""100 nanos""#, "0.0001"),
        (r#""1 nano""#, "0.000001"),
        (r#""1 minute""#, "60000"),
        (r#""1.5 hours""#, "5400000"),
        (r#""1 hour""#, "3600000"),
        (r#""2 days""#, "172800000"),
        (r#""1 day""#, "86400000"),
        (r#""1 week""#, "604800000"),
        (r#""2 weeks""#, "1209600000"),
        (r#""007 seconds""#, "7000"),
        (r#""5\t minutes""#, "300000"),
        (r#""5\u00a0minutes""#, "300000"),
        (r#""5\ufeffminutes""#, "300000"),
        (r#""0.1 seconds""#, "100"),
        (r#""200.1 days""#, "17288640000"),
        (r#""1.5 nanos""#, "0.000002"),
        (r#""0.4 nanos""#, "0"),
        (r#""1.0000005 millis""#, "1.000001"),
        (r#""1.0000004 millis""#, "1"),
        (r#""1.00000049999999999999999999999 millis""#, "1"),
        (r#""0.00000000000000000000001 weeks""#, "0"),
        (r#""0 seconds""#, "0"),
        (r#""-0 seconds""#, "0"),
        (r#""-5 minutes""#, "-300000"),
        (r#""-1.5 nanos""#, "-0.000002"),
        (r#""Infinity""#, "Infinity"),
        (r#""-Infinity""#, "-Infinity"),
        (r#""99999999999999999999 weeks""#, "6.0480000000000005e+28"),
        (r#""soon""#, "refused"),
        (r#""""#, "refused"),
        (r#"" 5 minutes ""#, "refused"),
        (r#""5 minutes ""#, "refused"),
        (r#""5 minutes\n""#, "refused"),
        (r#""5minutes""#, "refused"),
        (r#""5 MINUTES""#, "refused"),
        (r#"".5 seconds""#, "refused"),
        (r#""5. seconds""#, "refused"),
        (r#""1.2.3 seconds""#, "refused"),
        (r#""+5 minutes""#, "refused"),
        (r#""--5 minutes""#, "refused"),
        (r#""1e3 millis""#, "refused"),
        (r#""1_000 millis""#, "refused"),
        (r#""5 mins""#, "refused"),
        (r#""5""#, "refused"),
        (r#""5 ""#, "refused"),
        (r#""infinity""#, "refused"),
        (r#""NaN""#, "refused"),
        (r#""\u0665 minutes""#, "refused"),
        (r#"0"#, "0"),
        (r#"-0.0"#, "0"),
        (r#"1500"#, "1500"),
        (r#"1.5"#, "1.5"),
        (r#"5e-7"#, "0.000001"),
        (r#"60000.5"#, "60000.5"),
        (r#"-1"#, "-1"),
        (r#"-5"#, "-5"),
        (r#"-1.5e-6"#, "-0.000002"),
        (r#"1e300"#, "1e+300"),
        (r#"-1e300"#, "-1e+300"),
        (r#"[1,5]"#, "1000.000005"),
        (r#"[1.5,0]"#, "1500"),
        (r#"[0,1.5]"#, "0.000002"),
        (r#"[0,-1.5]"#, "-0.000002"),
        (r#"[0,0]"#, "0"),
        (r#"[1,-5]"#, "999.999995"),
        (r#"[-1,-5]"#, "-1000.000005"),
        (r#"[9007199,254740993]"#, "9007199254.740992"),
        (r#"[1e300,1e300]"#, "Infinity"),
        (r#"[-1e300,0]"#, "-Infinity"),
        (r#"[]"#, "refused"),
        (r#"[1]"#, "refused"),
        (r#"[1,5,6]"#, "refused"),
        (r#"["1",5]"#, "refused"),
        (r#"[null,1]"#, "refused"),
        (r#"[true,1]"#, "refused"),
        (r#"{}"#, "refused"),
        (r#"{"a":1}"#, "refused"),
        (r#"{"Hours":2}"#, "refused"),
        (r#"{"seconds":1}"#, "1000"),
        (r#"{"seconds":0}"#, "0"),
        (r#"{"seconds":null}"#, "0"),
        (r#"{"seconds":-1}"#, "-1000"),
        (
            r#"{"weeks":1,"days":1,"hours":1,"minutes":1,"seconds":1,"milliseconds":1,"microseconds":1,"nanoseconds":1}"#,
            "694861001.001001",
        ),
        (r#"{"hours":2,"extra":"x"}"#, "refused"),
        (r#"{"hours":1.1}"#, "3960000"),
        (r#"{"seconds":0.1}"#, "100"),
        (r#"{"milliseconds":0.5}"#, "0.5"),
        (r#"{"microseconds":1.5}"#, "0.0015"),
        (r#"{"nanoseconds":1.5}"#, "0.000002"),
        (r#"{"seconds":1.5,"nanoseconds":1}"#, "1500.000001"),
        (r#"{"seconds":1,"nanoseconds":-1}"#, "999.999999"),
        (r#"{"seconds":1e300,"nanoseconds":1}"#, "Infinity"),
        (r#"{"weeks":1e308}"#, "Infinity"),
        (r#"{"hours":"2"}"#, "7200000"),
        (r#"{"hours":" 0x10 "}"#, "57600000"),
        (r#"{"hours":[2]}"#, "7200000"),
        (r#"{"hours":[1,2]}"#, "0"),
        (r#"{"hours":[]}"#, "0"),
        (r#"{"hours":{}}"#, "0"),
        (r#"{"hours":true}"#, "3600000"),
        (r#"{"hours":false}"#, "0"),
        (r#"{"hours":""}"#, "0"),
        (r#"{"hours":"soon"}"#, "0"),
        (r#"{"hours":"inf"}"#, "0"),
        (r#"{"hours":"Infinity"}"#, "Infinity"),
        (r#"{"milliseconds":true}"#, "1"),
        (r#"{"milliseconds":"5"}"#, "0.000005"),
        (r#"{"milliseconds":"500"}"#, "0.0005"),
        (r#"{"seconds":1,"milliseconds":"5"}"#, "0.010005"),
        (r#"{"milliseconds":[5]}"#, "0.000005"),
        (r#"{"milliseconds":"soon"}"#, "refused"),
        (r#"{"milliseconds":"5","microseconds":1}"#, "5.001"),
        (r#"{"microseconds":"5"}"#, "0.005"),
        (r#"{"microseconds":"soon"}"#, "0"),
        (r#"{"nanoseconds":"5"}"#, "0.000005"),
        (r#"{"nanoseconds":"soon"}"#, "refused"),
        (r#"{"microseconds":1,"nanoseconds":""}"#, "0.001"),
        (r#"{"microseconds":1,"nanoseconds":false}"#, "0.001"),
        (r#"null"#, "refused"),
        (r#"true"#, "refused"),
        (r#"false"#, "refused"),
    ];

    #[test]
    fn a_duration_reads_as_typescript_reads_it() {
        let read = |json: &str| {
            let input: Value = serde_json::from_str(json).unwrap();
            duration_of("every", &input).map_or_else(|_| "refused".to_owned(), number_text)
        };
        let differs: Vec<_> = (READ.iter())
            .filter(|(json, expected)| read(json) != *expected)
            .map(|(json, expected)| (json, expected, read(json)))
            .collect();
        assert_eq!(differs, Vec::new());
    }

    #[test]
    fn rejects_unreadable_durations_with_the_exact_message() {
        for json in [
            r#""soon""#,
            r#"[1.0,"a"]"#,
            "[1e300]",
            "null",
            r#""5\nminutes ""#,
        ] {
            let input: Value = serde_json::from_str(json).unwrap();
            let shown = js_json::stringify(&input).unwrap();
            assert_eq!(
                duration_of("every(\"soon\")", &input).unwrap_err(),
                format!(
                    "every(\"soon\") cannot read {shown} as a duration. Write one such as \"5 minutes\"."
                )
            );
        }
        assert_eq!(
            duration_of("every", &json!([1e300])).unwrap_err(),
            "every cannot read [1e+300] as a duration. Write one such as \"5 minutes\"."
        );
    }

    #[test]
    fn refuses_duration_objects_with_unknown_units_and_names_the_units() {
        assert_eq!(
            duration_of("every", &json!({"minute": 5})).unwrap_err(),
            "every does not take `minute`. It takes `weeks`, `days`, `hours`, `minutes`, `seconds`, `milliseconds`, `microseconds`, `nanoseconds`."
        );
        assert_eq!(duration_of("every", &json!({"minutes": 5})), Ok(300_000.0));
        assert_eq!(
            duration_of("every", &json!({})).unwrap_err(),
            "every does not name a duration unit. It takes `weeks`, `days`, `hours`, `minutes`, `seconds`, `milliseconds`, `microseconds`, `nanoseconds`."
        );
    }

    #[test]
    fn a_time_below_zero_is_not_waited_for_and_durations_end_at_the_farthest_date() {
        assert_eq!(format_iso_after(1_000, -5_000.0), crate::iso::format(0.0));
        assert_eq!(format_iso_after(1_000, 1.75), crate::iso::format(1_001.0));
        assert_eq!(format_iso_after(1_000, f64::NAN), None);
        assert_eq!(
            format_iso_after(1_000, f64::INFINITY).as_deref(),
            Some(FAR_FUTURE_ISO)
        );
        assert_eq!(
            format_iso_after(1_000, f64::NEG_INFINITY),
            crate::iso::format(1_000.0)
        );
        assert_eq!(
            format_iso_after(1_000, 1e300).as_deref(),
            Some(FAR_FUTURE_ISO)
        );
        assert_eq!(
            format_iso_after(1_000, f64::MAX).as_deref(),
            Some(FAR_FUTURE_ISO)
        );
        assert_eq!(
            format_iso_after(0, FAR_FUTURE_MS).as_deref(),
            Some(FAR_FUTURE_ISO)
        );
        assert_eq!(
            format_iso_after(0, FAR_FUTURE_MS - 1.0),
            Some("9999-12-31T23:59:59.998Z".to_owned())
        );
        assert_eq!(
            format_iso_after(1_000, FAR_FUTURE_MS - 1_000.0).as_deref(),
            Some(FAR_FUTURE_ISO)
        );
        assert_eq!(
            format_iso_after(0, FAR_FUTURE_MS + 1.0).as_deref(),
            Some(FAR_FUTURE_ISO)
        );
        assert_eq!(wait_of(-5.0), Duration::ZERO);
        assert_eq!(wait_of(1_500.0), Duration::from_millis(1_500));
        assert_eq!(wait_of(f64::INFINITY), Duration::MAX);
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
