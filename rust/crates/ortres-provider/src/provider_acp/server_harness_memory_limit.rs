#![allow(dead_code)]
//! Harness memory limit helpers, ported from
//! `packages/provider-acp/src/server/harnessMemoryLimit.ts`.

use std::collections::HashMap;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

/// `Number(text)` of a trimmed text.
pub fn js_number(raw: &str) -> Option<f64> {
    let (sign, body) = if let Some(rest) = raw.strip_prefix('+') {
        (1.0, rest)
    } else if let Some(rest) = raw.strip_prefix('-') {
        (-1.0, rest)
    } else {
        (1.0, raw)
    };
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ] {
        if let Some(digits) = body.strip_prefix(prefix) {
            if digits.is_empty() || !digits.chars().all(|ch| ch.is_digit(radix)) {
                return None;
            }
            let value = u128::from_str_radix(digits, radix).ok()? as f64;
            return Some(sign * value);
        }
    }
    raw.parse::<f64>().ok()
}

/// The native resource monitor's `supervise` mode bounds one harness and every tool it
/// starts (Windows Job Object, Unix polled tree kill). It is off unless
/// `T3_HARNESS_MEMORY_LIMIT_BYTES` names a byte count: one harness serves a whole team, so a cap
/// stops every member at once.
pub fn harness_memory_limit_bytes(env: &HashMap<String, String>) -> i64 {
    let raw = env
        .get("T3_HARNESS_MEMORY_LIMIT_BYTES")
        .map(|value| js_trim(value));
    let parsed = match raw {
        None | Some("") => None,
        Some(raw) => js_number(raw),
    };
    match parsed {
        Some(parsed)
            if parsed.is_finite()
                && parsed.fract() == 0.0
                && parsed.abs() <= MAX_SAFE_INTEGER
                && parsed > 0.0 =>
        {
            parsed as i64
        }
        _ => 0,
    }
}

/// `MemoryLimitedCommand`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryLimitedCommand {
    pub command: String,
    pub args: Vec<String>,
}

/// `wrapCommandForHarnessMemoryLimit`.
pub fn wrap_command_for_harness_memory_limit(
    supervisor_path: Option<&str>,
    limit_bytes: i64,
    parent_pid: i64,
    command: &str,
    args: &[String],
) -> Option<MemoryLimitedCommand> {
    let supervisor_path = supervisor_path?;
    if js_trim(supervisor_path).is_empty() || limit_bytes <= 0 {
        return None;
    }
    let mut wrapped = vec![
        "supervise".to_owned(),
        "--limit-bytes".to_owned(),
        limit_bytes.to_string(),
        "--parent-pid".to_owned(),
        parent_pid.to_string(),
        "--".to_owned(),
        command.to_owned(),
    ];
    wrapped.extend(args.iter().cloned());
    Some(MemoryLimitedCommand {
        command: supervisor_path.to_owned(),
        args: wrapped,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn env(value: Option<&str>) -> HashMap<String, String> {
        let mut map = HashMap::new();
        if let Some(value) = value {
            map.insert("T3_HARNESS_MEMORY_LIMIT_BYTES".to_owned(), value.to_owned());
        }
        map
    }

    #[test]
    fn is_off_unless_the_variable_names_a_byte_count() {
        assert_eq!(harness_memory_limit_bytes(&env(None)), 0);
        for value in ["", "lots", "-1", "0"] {
            assert_eq!(harness_memory_limit_bytes(&env(Some(value))), 0, "{value}");
        }
    }

    #[test]
    fn accepts_a_byte_count() {
        assert_eq!(
            harness_memory_limit_bytes(&env(Some(" 3221225472 "))),
            3_221_225_472
        );
    }

    #[test]
    fn runs_the_command_through_the_supervisor_with_its_parent_and_limit() {
        assert_eq!(
            wrap_command_for_harness_memory_limit(
                Some("/opt/t3/t3-resource-monitor"),
                4_294_967_296,
                42,
                "/usr/bin/kilo",
                &["acp".to_owned(), "--stdio".to_owned()],
            ),
            Some(MemoryLimitedCommand {
                command: "/opt/t3/t3-resource-monitor".to_owned(),
                args: vec![
                    "supervise".to_owned(),
                    "--limit-bytes".to_owned(),
                    "4294967296".to_owned(),
                    "--parent-pid".to_owned(),
                    "42".to_owned(),
                    "--".to_owned(),
                    "/usr/bin/kilo".to_owned(),
                    "acp".to_owned(),
                    "--stdio".to_owned(),
                ],
            })
        );
    }

    #[test]
    fn leaves_the_command_alone_without_a_supervisor_or_with_the_cap_disabled() {
        let args = ["acp".to_owned()];
        assert_eq!(
            wrap_command_for_harness_memory_limit(None, 1, 1, "kilo", &args),
            None
        );
        assert_eq!(
            wrap_command_for_harness_memory_limit(Some("  "), 1, 1, "kilo", &args),
            None
        );
        assert_eq!(
            wrap_command_for_harness_memory_limit(
                Some("/bin/t3-resource-monitor"),
                0,
                1,
                "kilo",
                &args
            ),
            None
        );
    }
}
