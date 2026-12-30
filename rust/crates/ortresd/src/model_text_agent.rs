//! The ops for the text and the harness code that `evals/mcp-tool-use` replays.

use std::sync::Arc;

use axum::body::Bytes;
use ortres_orchestration::context_handoff_delivery::with_inline_context;
use ortres_orchestration::context_handoff_service::{SideChatDigestEntry, make_side_chat_context};
use ortres_orchestration::pull_request_sync_reactor::ShellCommands;
use ortres_provider::claude_query_options::{ClaudeQueryOptionsInput, make_claude_query_options};
use ortres_provider::codex_developer_instructions::{
    CodexRuntimeInfo, T3CodeToolAvailability, build_codex_additional_context,
};
use ortres_provider::provider_core::server_inference_gateway::{
    InferenceApiProtocol, ManagedInferenceModel, ManagedInferenceServer,
};
use ortres_provider::provider_core::server_mcp_tool_profile::{
    McpToolProfile, tools_for_mcp_profile,
};
use ortres_provider::provider_core::server_runtime_instructions::build_runtime_instructions;
use ortres_provider::provider_opencode::server_adapter::task_session_id::t3_orchestration_system_prompt;
use ortres_provider::runtime_instructions::{
    PULL_REQUEST_LINKING_INSTRUCTIONS, t3_code_orchestration_instructions,
};
use serde_json::{Map, Value, json};

use super::{OpResult, field, optional};
use crate::inference::inference_gateway::{
    JsonText, NamespaceNames, NamespacedName, ResponseRestorer, flatten_namespace_tools,
    static_prefix,
};

pub async fn run(op: &str, input: Value) -> OpResult {
    Ok(match op {
        "orchestrationInstructions" => json!({
            "T3_CODE_ORCHESTRATION_INSTRUCTIONS": t3_code_orchestration_instructions(),
        }),
        "pullRequestLinkingInstructions" => json!(PULL_REQUEST_LINKING_INSTRUCTIONS),
        "childPullRequestReportNext" => {
            json!(crate::mcp::toolkits::pull_requests::handlers::CHILD_PULL_REQUEST_REPORT_NEXT)
        }
        "t3OrchestrationSystemPrompt" => {
            let prompt = t3_orchestration_system_prompt(
                field(&input, "hasT3Mcp")?,
                field(&input, "hasDeviceTools")?,
            );
            json!((!prompt.is_empty()).then_some(prompt))
        }
        "buildRuntimeInstructions" => {
            let text = |name: &str| optional::<String>(&input, name);
            json!(build_runtime_instructions(
                &field::<String>(&input, "harness")?,
                text("model")?.as_deref(),
                text("modelName")?.as_deref(),
                text("reasoningEffort")?.as_deref(),
                optional(&input, "pullRequestLinking")?,
                input.get("runtimePolicy"),
            ))
        }
        "buildCodexAdditionalContext" => {
            let model: String = field(&input, "model")?;
            let model_name: Option<String> = optional(&input, "modelName")?;
            let effort: Option<String> = optional(&input, "reasoningEffort")?;
            let runtime = CodexRuntimeInfo {
                model: &model,
                model_name: model_name.as_deref(),
                reasoning_effort: effort.as_deref(),
            };
            let tools = T3CodeToolAvailability {
                browser: field(&input, "browser")?,
                device: field(&input, "device")?,
            };
            Value::Object(build_codex_additional_context(&runtime, tools))
        }
        "claudeQueryOptions" => claude_query_options(input)?,
        "taskPrompt" => {
            let role: Option<String> = optional(&input, "role")?;
            json!(crate::mcp::delegated_task_modes::task_prompt(
                &field::<String>(&input, "task")?,
                role.as_deref(),
            ))
        }
        "makeSideChatContext" => {
            let digest: Vec<Value> = field(&input, "digest")?;
            let entries: Vec<SideChatDigestEntry<'_>> = digest
                .iter()
                .map(|entry| match entry.as_str() {
                    Some(line) => SideChatDigestEntry::Line(line),
                    None => SideChatDigestEntry::Item(entry),
                })
                .collect();
            let parent: String = field(&input, "parentThreadId")?;
            json!(make_side_chat_context(&parent, &entries))
        }
        "withInlineContext" => json!(with_inline_context(
            &field::<String>(&input, "context")?,
            &field::<String>(&input, "userText")?,
        )),
        "changeRequestsCreatedBy" => {
            let definitions = crate::forge::source_control_definitions::registry::built_in_source_control_definitions()?;
            let hosts = crate::source_control::thread_pull_requests::Hosts(Arc::new(definitions));
            let commands =
                ShellCommands::new(Arc::new(hosts)).map_err(|error| error.to_string())?;
            json!(commands.change_requests_created_by(
                &field::<String>(&input, "input")?,
                &field::<String>(&input, "output")?,
            ))
        }
        "toolsForMcpProfile" => {
            let names: Vec<String> = field(&input, "names")?;
            let profile = match field::<String>(&input, "profile")?.as_str() {
                "full" => McpToolProfile::Full,
                "lean" => McpToolProfile::Lean,
                other => return Err(format!("unknown tool profile: {other}")),
            };
            let tools: Vec<Value> = names.iter().map(|name| json!({ "name": name })).collect();
            let kept = tools_for_mcp_profile(&tools, profile);
            json!(kept.iter().map(|tool| &tool["name"]).collect::<Vec<_>>())
        }
        "inferenceStaticPrefix" => inference_static_prefix(&input)?,
        "codexModelCatalog" => {
            let server = managed_server(&field(&input, "server")?)?;
            crate::provider::codex_gateway::codex_model_catalog(&server)
        }
        "flattenNamespaceTools" => {
            let mut body: Map<String, Value> = field(&input, "body")?;
            match flatten_namespace_tools(&mut body) {
                None => Value::Null,
                Some(names) => {
                    let mut names: Vec<(String, NamespacedName)> = names.0.into_iter().collect();
                    names.sort_by(|left, right| left.0.cmp(&right.0));
                    let names: Vec<Value> = names
                        .into_iter()
                        .map(|(flat, named)| {
                            json!([flat, { "namespace": named.namespace, "name": named.name }])
                        })
                        .collect();
                    json!({ "body": body, "names": names })
                }
            }
        }
        "restoreResponse" => restore_response(&input)?,
        other => return Err(format!("unknown op: {other}")),
    })
}

/// `makeClaudeQueryOptions` for a session on `input.model`, with what its hooks answer.
fn claude_query_options(mut input: Value) -> OpResult {
    let model: String = field(&input, "model")?;
    let selection = json!({ "instanceId": "claudeAgent", "model": model });
    let compiled = crate::claude_model_options::compile_claude_model_selection(&selection, None);
    let compiled = crate::provider::claude_adapter_v2::options_selection(&compiled);
    if let Some(input) = input.as_object_mut() {
        input
            .entry("nativeThreadId")
            .or_insert_with(|| json!("mcp-tool-use-eval"));
    }
    let asked: ClaudeQueryOptionsInput =
        serde_json::from_value(input).map_err(|error| format!("input: {error}"))?;
    let mut options = make_claude_query_options(&asked, &compiled)
        .ok_or("these options are ones only Node could build")?;
    let subagent_start = options["hooks"].get("SubagentStart").is_some();
    options["subagentStartContext"] = if subagent_start {
        let output = crate::provider::claude_adapter_v2::subagent_start_output();
        output["hookSpecificOutput"]["additionalContext"].clone()
    } else {
        Value::Null
    };
    Ok(options)
}

fn inference_static_prefix(input: &Value) -> OpResult {
    let protocol = match field::<String>(input, "protocol")?.as_str() {
        "chat-completions" => InferenceApiProtocol::ChatCompletions,
        "completions" => InferenceApiProtocol::Completions,
        "responses" => InferenceApiProtocol::Responses,
        "messages" => InferenceApiProtocol::Messages,
        other => return Err(format!("unknown protocol: {other}")),
    };
    let body: Map<String, Value> = field(input, "body")?;
    let mut json =
        JsonText::parse(&Value::Object(body).to_string()).ok_or("input.body could not be read")?;
    let Value::Object(body) = json.value.take() else {
        return Err("input.body is not an object".to_owned());
    };
    Ok(json!(static_prefix(protocol, &json, &body)))
}

fn managed_server(server: &Value) -> Result<ManagedInferenceServer, String> {
    let models: Vec<Value> = field(server, "models")?;
    let model = |model: &Value| {
        Ok::<_, String>(ManagedInferenceModel {
            id: field(model, "id")?,
            context_window: optional(model, "contextWindow")?,
            max_output_tokens: optional(model, "maxOutputTokens")?,
            reasoning_efforts: optional(model, "reasoningEfforts")?,
            images: optional(model, "images")?,
        })
    };
    Ok(ManagedInferenceServer {
        server_id: field(server, "serverId")?,
        display_name: field(server, "displayName")?,
        models: models.iter().map(model).collect::<Result<_, _>>()?,
    })
}

/// A whole upstream response through the gateway's restorer, as one that does not stream.
fn restore_response(input: &Value) -> OpResult {
    let names: Vec<(String, Value)> = field(input, "names")?;
    let names = names
        .into_iter()
        .map(|(flat, named)| {
            let named = NamespacedName {
                namespace: field(&named, "namespace")?,
                name: field(&named, "name")?,
            };
            Ok::<_, String>((flat, named))
        })
        .collect::<Result<_, _>>()?;
    let mut restorer = ResponseRestorer::new(NamespaceNames(names), false);
    let raw: String = field(input, "raw")?;
    let mut restored = restorer.push(Bytes::from(raw)).to_vec();
    restored.extend_from_slice(&restorer.flush());
    Ok(json!(String::from_utf8_lossy(&restored)))
}
