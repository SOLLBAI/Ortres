#![allow(dead_code)]

//! `CodexDeveloperInstructions.ts` (apps/server/src/provider/CodexDeveloperInstructions.ts).

use serde_json::{Map, Value, json};

use crate::runtime_instructions::{
    RuntimeInstructionsInput, T3_CODE_BROWSER_TOOL_INSTRUCTIONS, T3_CODE_ORCHESTRATION_SECTIONS,
    build_runtime_instructions, t3_code_device_tool_instructions,
};

/// Codex silently truncates additionalContext values over 1,000 tokens, counted as UTF-8 bytes / 4.
pub const CODEX_ADDITIONAL_CONTEXT_VALUE_MAX_BYTES: usize = 4_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct T3CodeToolAvailability {
    pub browser: bool,
    pub device: bool,
}

impl From<bool> for T3CodeToolAvailability {
    fn from(available: bool) -> Self {
        Self {
            browser: available,
            device: false,
        }
    }
}

impl Default for T3CodeToolAvailability {
    fn default() -> Self {
        Self::from(true)
    }
}

/// Instructions for unavailable tools would steer the model away from its remaining automation.
fn tool_instructions(availability: impl Into<T3CodeToolAvailability>) -> String {
    let tools = availability.into();
    let device = tools.device.then(t3_code_device_tool_instructions);
    let mut parts = Vec::new();
    if tools.browser {
        parts.push(T3_CODE_BROWSER_TOOL_INSTRUCTIONS);
    }
    if let Some(device) = device.as_deref() {
        parts.push(device);
    }
    parts.join("\n\n")
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CodexRuntimeInfo<'a> {
    pub model: &'a str,
    pub model_name: Option<&'a str>,
    pub reasoning_effort: Option<&'a str>,
}

/// Keep this outside collaboration mode; model-catalog mode text overrides client
/// developer_instructions.
pub fn build_codex_additional_context(
    runtime: &CodexRuntimeInfo<'_>,
    tools_available: impl Into<T3CodeToolAvailability>,
) -> Map<String, Value> {
    let tools = tool_instructions(tools_available);
    let mut context = Map::new();
    for (index, section) in T3_CODE_ORCHESTRATION_SECTIONS.iter().enumerate() {
        context.insert(
            format!("t3_code_orchestration_{:02}", index + 1),
            json!({ "kind": "application", "value": section }),
        );
    }
    context.insert(
        "t3_code_runtime".to_owned(),
        json!({
            "kind": "application",
            "value": build_runtime_instructions(&RuntimeInstructionsInput {
                harness: "Codex",
                model: Some(runtime.model),
                model_name: runtime.model_name,
                reasoning_effort: runtime.reasoning_effort,
                ..RuntimeInstructionsInput::default()
            }),
        }),
    );
    if !tools.is_empty() {
        context.insert(
            "t3_code_tools".to_owned(),
            json!({ "kind": "application", "value": tools }),
        );
    }
    context
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn context_value<'a>(context: &'a Map<String, Value>, key: &str) -> &'a str {
        context
            .get(key)
            .and_then(|entry| entry.get("value"))
            .and_then(Value::as_str)
            .expect("entry value")
    }

    #[test]
    fn entries_stay_within_codex_per_entry_cap() {
        let runtime = CodexRuntimeInfo {
            model: "custom-model",
            model_name: Some("Custom 🦊 Model"),
            reasoning_effort: Some("xhigh"),
        };
        for context in [
            build_codex_additional_context(&runtime, true),
            build_codex_additional_context(
                &runtime,
                T3CodeToolAvailability {
                    browser: true,
                    device: true,
                },
            ),
        ] {
            for (key, entry) in context {
                let bytes = entry["value"].as_str().expect("entry value").len();
                assert!(
                    bytes <= CODEX_ADDITIONAL_CONTEXT_VALUE_MAX_BYTES,
                    "{key}: {bytes} UTF-8 bytes exceeds Codex's {CODEX_ADDITIONAL_CONTEXT_VALUE_MAX_BYTES}-byte per-entry cap"
                );
            }
        }
    }

    #[test]
    fn flattens_multiline_runtime_info_into_single_line() {
        let context = build_codex_additional_context(
            &CodexRuntimeInfo {
                model: "gpt\n5.3\ncodex",
                reasoning_effort: Some(" high\neffort "),
                ..CodexRuntimeInfo::default()
            },
            true,
        );
        let instructions = context_value(&context, "t3_code_runtime");
        assert!(instructions.contains("as gpt 5.3 codex with high effort reasoning effort"));
        let start = instructions
            .find("<runtime_info>")
            .expect("runtime info start")
            + "<runtime_info>".len();
        let end = instructions
            .find("</runtime_info>")
            .expect("runtime info end");
        assert!(!instructions[start..end].contains('\n'));
    }

    #[test]
    fn routes_subagents_native_first_and_delegates_the_rest() {
        let context = build_codex_additional_context(
            &CodexRuntimeInfo {
                model: "gpt-6.1-sol",
                ..CodexRuntimeInfo::default()
            },
            true,
        );
        let orchestration = context
            .iter()
            .filter(|(key, _)| key.starts_with("t3_code_orchestration_"))
            .map(|(_, entry)| entry["value"].as_str().expect("entry value"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(orchestration.contains("use your native tool when the child uses your provider"));
        assert!(orchestration.contains("`run_in_background:false`"));
        assert!(orchestration.contains("A native type on another provider's model"));
        assert!(
            orchestration
                .contains("Background agent: `delegate_task`, never a background `Agent`.")
        );
        assert!(
            orchestration
                .contains("Every new delegate review or re-check is a new `delegate_task`")
        );
        assert!(orchestration.contains("never a `t3_thread_send`"));
        assert!(!orchestration.contains("inheritedOptions"));
        assert!(!orchestration.contains("Prefer native"));
        assert!(!orchestration.contains("acp-mcp-call"));
    }

    #[test]
    fn orders_context_entries_for_codex_key_order() {
        let context = build_codex_additional_context(
            &CodexRuntimeInfo {
                model: "gpt-6.1-sol",
                ..CodexRuntimeInfo::default()
            },
            true,
        );
        assert_eq!(
            context.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "t3_code_orchestration_01",
                "t3_code_orchestration_02",
                "t3_code_orchestration_03",
                "t3_code_runtime",
                "t3_code_tools",
            ]
        );
    }

    #[test]
    fn adds_shared_device_block_only_when_session_holds_device_access() {
        let runtime = CodexRuntimeInfo {
            model: "gpt-6.1-sol",
            ..CodexRuntimeInfo::default()
        };
        let tools = |device: bool| {
            let context = build_codex_additional_context(
                &runtime,
                T3CodeToolAvailability {
                    browser: true,
                    device,
                },
            );
            context_value(&context, "t3_code_tools").to_owned()
        };
        let device_instructions = t3_code_device_tool_instructions();
        let with_device = tools(true);
        assert!(with_device.contains(&device_instructions));
        assert!(with_device.contains("## Ortres browser"));
        assert!(!with_device.contains("ToolSearch"));
        let without_device = tools(false);
        assert!(without_device.contains("## Ortres browser"));
        assert!(!without_device.contains("## Ortres devices"));
    }

    #[test]
    fn boolean_availability_maps_to_browser_only() {
        let runtime = CodexRuntimeInfo {
            model: "gpt-6.1-sol",
            ..CodexRuntimeInfo::default()
        };
        let enabled = build_codex_additional_context(&runtime, true);
        assert_eq!(
            context_value(&enabled, "t3_code_tools"),
            T3_CODE_BROWSER_TOOL_INSTRUCTIONS
        );
        let disabled = build_codex_additional_context(&runtime, false);
        assert!(!disabled.contains_key("t3_code_tools"));
    }
}
