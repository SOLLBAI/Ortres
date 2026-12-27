#![allow(dead_code)]
//! Shared types and protobuf/launch helpers for Antigravity child work, ported from
//! `apps/server/src/provider/acp/AntigravityChildWork.ts` lines 1–303.
//!
//! NOT DONE: `findInvokeRecord` (and its helpers `complete`, `decodeInvokeRecord`,
//! `plannerInvokeCallIds`, `messages`/`message`/`text`) are either not in the declared scope or
//! depend on `complete` defined after line 303; they are left for the later part files.

pub mod complete;
#[path = "find_detached_invoke_record.rs"]
pub mod find_detached_invoke_record;
pub mod native_child_work;

use serde::{Deserialize, Serialize};
use serde_json::Value;

// Field numbers from the runtime's trajectory protos (exa.cortex_pb).
pub const STEP_METADATA: u64 = 5;
pub const METADATA_TOOL_CALL: u64 = 4;
pub const STEP_PLANNER_RESPONSE: u64 = 20;
pub const PLANNER_TOOL_CALLS: u64 = 7;
pub const STEP_INVOKE_SUBAGENT: u64 = 143;
pub const INVOKE_SPECS: u64 = 9;
pub const INVOKE_RESULTS: u64 = 10;
pub const INVOKE_SUBAGENT_STEP_TYPE: u64 = 127;

// One open reads at most this much; past any bound the batch view stays as it was.
pub const MAX_STEP_BYTES: u64 = 1024 * 1024;
pub const MAX_INVOKE_ROWS: u64 = 200;
pub const MAX_SCAN_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_CHILDREN: usize = 16;
pub const TRANSCRIPT_BYTE_CAP: usize = 256 * 1024;
pub const BATCH_TRANSCRIPT_BYTES: usize = 512 * 1024;
pub const STEP_TEXT_CAP: usize = 4_000;
pub const TOOL_INPUT_CAP: usize = 1_000;
pub const MAX_MESSAGE_FILES: usize = 256;
pub const MAX_DETACHED_CHILDREN: usize = 64;

/// T3's title for a batch whose launch text it never saw.
pub const ANTIGRAVITY_SUBAGENT_BATCH_TITLE: &str = "Antigravity subagent batch";

/// `AntigravityChildLaunch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityChildLaunch {
    pub role: String,
    pub prompt: String,
}

/// `LaunchInput` schema struct (`Role`, `Prompt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchInput {
    #[serde(rename = "Role")]
    pub role: String,
    #[serde(rename = "Prompt")]
    pub prompt: String,
}

fn decode_launch_input(value: &Value) -> Option<LaunchInput> {
    let object = value.as_object()?;
    let role = object.get("Role")?.as_str()?;
    let prompt = object.get("Prompt")?.as_str()?;
    Some(LaunchInput {
        role: role.to_owned(),
        prompt: prompt.to_owned(),
    })
}

/// `decodeLaunchInput`: `Subagents` non-empty batch first, then flat `LaunchInput`.
fn decode_launch_value(value: &Value) -> Option<Vec<LaunchInput>> {
    if let Some(subagents) = value
        .as_object()
        .and_then(|object| object.get("Subagents"))
        .and_then(Value::as_array)
        && !subagents.is_empty()
    {
        let mut entries = Vec::with_capacity(subagents.len());
        let mut valid = true;
        for entry in subagents {
            match decode_launch_input(entry) {
                Some(entry) => entries.push(entry),
                None => {
                    valid = false;
                    break;
                }
            }
        }
        if valid {
            return Some(entries);
        }
    }
    decode_launch_input(value).map(|single| vec![single])
}

/// `antigravitySubagentLaunches`: `None` when the input is not a launch shape.
pub fn antigravity_subagent_launches(input: &Value) -> Option<Vec<AntigravityChildLaunch>> {
    decode_launch_value(input).map(|entries| {
        entries
            .into_iter()
            .map(|entry| AntigravityChildLaunch {
                role: entry.role,
                prompt: entry.prompt,
            })
            .collect()
    })
}

/// `describeAntigravitySubagentLaunches` returns `(title, prompt)`.
pub fn describe_antigravity_subagent_launches(
    launches: &[AntigravityChildLaunch],
) -> (String, String) {
    if launches.len() == 1
        && let Some(only) = launches.first()
    {
        return (only.role.clone(), only.prompt.clone());
    }
    let title = launches
        .iter()
        .map(|launch| launch.role.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let prompt = launches
        .iter()
        .map(|launch| format!("{}\n{}", launch.role, launch.prompt))
        .collect::<Vec<_>>()
        .join("\n\n");
    (title, prompt)
}

fn varint(bytes: &[u8], offset: &mut usize) -> Result<u64, String> {
    let mut value: u128 = 0;
    let mut shift = 0u32;
    while shift < 64 {
        let Some(byte) = bytes.get(*offset).copied() else {
            return Err("Truncated varint".to_owned());
        };
        *offset += 1;
        value += u128::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(value as u64);
        }
        shift += 7;
    }
    Err("Overlong varint".to_owned())
}

/// `protoFields`: length-delimited fields only; varints and fixed values are skipped.
pub fn proto_fields(bytes: &[u8]) -> Result<Vec<(u64, Vec<u8>)>, String> {
    let mut fields: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut offset = 0usize;
    while offset < bytes.len() {
        let key = varint(bytes, &mut offset)?;
        let wire = key % 8;
        let field = key / 8;
        if wire == 0 {
            varint(bytes, &mut offset)?;
        } else if wire == 1 {
            offset += 8;
        } else if wire == 5 {
            offset += 4;
        } else if wire == 2 {
            let length = varint(bytes, &mut offset)?;
            let remaining = (bytes.len() - offset.min(bytes.len())) as u64;
            if length > remaining {
                return Err("Truncated field".to_owned());
            }
            let length = length as usize;
            let end = offset + length;
            let Some(value) = bytes.get(offset..end) else {
                return Err("Truncated field".to_owned());
            };
            fields.push((field, value.to_vec()));
            offset = end;
        } else {
            return Err("Unsupported wire type".to_owned());
        }
    }
    if offset > bytes.len() {
        return Err("Truncated field".to_owned());
    }
    Ok(fields)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn launch(role: &str, prompt: &str) -> AntigravityChildLaunch {
        AntigravityChildLaunch {
            role: role.to_owned(),
            prompt: prompt.to_owned(),
        }
    }

    #[test]
    fn decodes_batch_and_flat_launch_inputs() {
        assert_eq!(
            antigravity_subagent_launches(&json!({
                "Subagents": [
                    {"Role": "Reader", "Prompt": "Read this"},
                    {"Role": "Tester", "Prompt": "Run tests"},
                ],
            })),
            Some(vec![
                launch("Reader", "Read this"),
                launch("Tester", "Run tests")
            ])
        );
        assert_eq!(
            antigravity_subagent_launches(
                &json!({"TypeName": "research", "Role": "Reader", "Prompt": "Read this"})
            ),
            Some(vec![launch("Reader", "Read this")])
        );
        assert_eq!(
            antigravity_subagent_launches(
                &json!({"Subagents": [], "Role": "Reader", "Prompt": "Read this"})
            ),
            Some(vec![launch("Reader", "Read this")])
        );
        assert_eq!(
            antigravity_subagent_launches(&json!({"Subagents": "nope"})),
            None
        );
        assert_eq!(
            antigravity_subagent_launches(&json!({"Role": "Reader"})),
            None
        );
        assert_eq!(antigravity_subagent_launches(&json!("not an object")), None);
        assert_eq!(
            antigravity_subagent_launches(&json!({"Subagents": [{"Role": "Reader", "Prompt": 1}]})),
            None
        );
    }

    #[test]
    fn describes_one_launch_and_batches() {
        assert_eq!(
            describe_antigravity_subagent_launches(&[launch("\u{FEFF}Marked", "Check the mark")]),
            ("\u{FEFF}Marked".to_owned(), "Check the mark".to_owned())
        );
        assert_eq!(
            describe_antigravity_subagent_launches(&[
                launch("Reader", "Read this"),
                launch("Tester", "Run tests"),
            ]),
            (
                "Reader, Tester".to_owned(),
                "Reader\nRead this\n\nTester\nRun tests".to_owned()
            )
        );
        assert_eq!(
            describe_antigravity_subagent_launches(&[]),
            (String::new(), String::new())
        );
    }

    #[test]
    fn exposes_the_batch_title_constant() {
        assert_eq!(
            ANTIGRAVITY_SUBAGENT_BATCH_TITLE,
            "Antigravity subagent batch"
        );
    }

    #[test]
    fn reads_length_delimited_fields_and_skips_other_wire_types() {
        let bytes = [
            0x0a, 0x02, 0x01, 0x02, // field 1, length 2
            0x10, 0x96, 0x01, // field 2, varint
            0x19, 1, 2, 3, 4, 5, 6, 7, 8, // field 3, fixed64
            0x25, 1, 2, 3, 4, // field 4, fixed32
            0x82, 0x01, 0x01, 0xff, // field 16, length 1
        ];
        assert_eq!(
            proto_fields(&bytes),
            Ok(vec![(1, vec![0x01, 0x02]), (16, vec![0xff]),])
        );
    }

    #[test]
    fn proto_field_errors_match_the_ts_messages() {
        assert_eq!(proto_fields(&[0x80]).unwrap_err(), "Truncated varint");
        assert_eq!(
            proto_fields(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80])
                .unwrap_err(),
            "Overlong varint"
        );
        assert_eq!(
            proto_fields(&[0x0a, 0x05, 0x01]).unwrap_err(),
            "Truncated field"
        );
        assert_eq!(proto_fields(&[0x1b]).unwrap_err(), "Unsupported wire type");
        assert_eq!(proto_fields(&[0x09, 0x01]).unwrap_err(), "Truncated field");
        assert_eq!(proto_fields(&[]), Ok(Vec::new()));
    }
}
