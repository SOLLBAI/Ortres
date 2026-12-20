#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/cacheCompactionExtensionSource.ts`.
//!
//! `registerT3CacheCompaction` is embedded in the generated Pi extension snippet in TS. The
//! Rust port keeps the exact snippet constants and exposes the same registration flow plus the
//! pure helpers over explicit Pi interfaces.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// Turns kept verbatim after a prefix-reusing compaction, within Pi's keepRecentTokens.
pub const PI_T3_COMPACTION_KEEP_TURNS: usize = 2;
/// Below this much free context for the summary, Pi's own compaction runs instead.
pub const PI_T3_COMPACTION_MIN_OUTPUT_TOKENS: usize = 8_192;

/// `PI_T3_COMPACTION_INSTRUCTION`.
pub const PI_T3_COMPACTION_INSTRUCTION: &str = "Stop working on the task for a moment. Your context is about to be compacted: everything above this message, except the most recent turns, will be replaced by a summary that you write now. Do not call any tools. If an earlier summary appears above, carry its information forward.\n\nWrite a structured context checkpoint that you will use to continue the work, in this exact format:\n\n## Goal\n[What is the user trying to accomplish? Can be multiple items if the session covers different tasks.]\n\n## Constraints & Preferences\n- [Every constraint, preference, or requirement the user stated]\n- [Or \"(none)\" if none were mentioned]\n\n## Progress\n### Done\n- [x] [Completed tasks/changes]\n\n### In Progress\n- [ ] [Current work]\n\n### Blocked\n- [Issues preventing progress, if any]\n\n## Key Decisions\n- **[Decision]**: [Brief rationale]\n\n## Next Steps\n1. [Ordered list of what should happen next]\n\n## Critical Context\n- [Any data, examples, or references needed to continue]\n- [Or \"(none)\" if not applicable]\n\nKeep each section concise. Preserve exact file paths, function names, commands, and error messages. Never include secrets, credentials, tokens, passwords, or their values; name only the approved way to retrieve them again.";
/// `PI_T3_CACHE_COMPACTION_SNIPPET`.
pub const PI_T3_CACHE_COMPACTION_SNIPPET: &str = "const COMPACTION_KEEP_TURNS = 2;\nconst COMPACTION_MIN_OUTPUT_TOKENS = 8192;\nconst COMPACTION_INSTRUCTION = \"Stop working on the task for a moment. Your context is about to be compacted: everything above this message, except the most recent turns, will be replaced by a summary that you write now. Do not call any tools. If an earlier summary appears above, carry its information forward.\\n\\nWrite a structured context checkpoint that you will use to continue the work, in this exact format:\\n\\n## Goal\\n[What is the user trying to accomplish? Can be multiple items if the session covers different tasks.]\\n\\n## Constraints & Preferences\\n- [Every constraint, preference, or requirement the user stated]\\n- [Or \\\"(none)\\\" if none were mentioned]\\n\\n## Progress\\n### Done\\n- [x] [Completed tasks/changes]\\n\\n### In Progress\\n- [ ] [Current work]\\n\\n### Blocked\\n- [Issues preventing progress, if any]\\n\\n## Key Decisions\\n- **[Decision]**: [Brief rationale]\\n\\n## Next Steps\\n1. [Ordered list of what should happen next]\\n\\n## Critical Context\\n- [Any data, examples, or references needed to continue]\\n- [Or \\\"(none)\\\" if not applicable]\\n\\nKeep each section concise. Preserve exact file paths, function names, commands, and error messages. Never include secrets, credentials, tokens, passwords, or their values; name only the approved way to retrieve them again.\";\nconst PREFIX_MISMATCH = \"t3-compaction-prefix-mismatch\";\n\nfunction isManagedModel<M extends { provider: string; api: string }>(model: M | undefined): model is M {\n  const provider = process.env[\"T3_GATEWAY_PROVIDER\"];\n  return provider !== undefined && model?.provider === provider && model?.api === \"openai-completions\";\n}\n\n// Output caps do not enter the prompt, so they may differ between the two requests.\nfunction requestShape(payload: Record<string, unknown>): string {\n  const { messages: _messages, max_tokens: _max, max_completion_tokens: _maxCompletion, ...rest } = payload;\n  return JSON.stringify(rest);\n}\n\nfunction extendsRequest(previous: unknown, next: unknown): boolean {\n  if (typeof previous !== \"object\" || previous === null || typeof next !== \"object\" || next === null) return false;\n  const before = previous as Record<string, unknown>;\n  const after = next as Record<string, unknown>;\n  const prefix = before.messages;\n  const messages = after.messages;\n  if (!Array.isArray(prefix) || !Array.isArray(messages) || messages.length <= prefix.length) return false;\n  if (requestShape(before) !== requestShape(after)) return false;\n  return prefix.every((message, index) => JSON.stringify(message) === JSON.stringify(messages[index]));\n}\n\ntype ProjectedEntry = { sourceEntry: { id: string; type: string }; messages: Array<{ role: string }> };\n\n/** The last COMPACTION_KEEP_TURNS assistant turns, with the user prompt that opened the oldest one. */\nfunction keptBoundaryIndex(entries: ReadonlyArray<ProjectedEntry>, piKeptId: string): number | undefined {\n  const piIndex = entries.findIndex((entry) => entry.sourceEntry.id === piKeptId);\n  if (piIndex === -1) return undefined;\n  let turns = 0;\n  let boundary = -1;\n  for (let index = entries.length - 1; index > piIndex; index -= 1) {\n    if (!entries[index]!.messages.some((message) => message.role === \"assistant\")) continue;\n    turns += 1;\n    boundary = index;\n    if (turns === COMPACTION_KEEP_TURNS) break;\n  }\n  if (boundary === -1) return piIndex;\n  for (let index = boundary - 1; index > piIndex; index -= 1) {\n    const messages = entries[index]!.messages;\n    if (messages.length === 0) continue;\n    if (messages.some((message) => message.role === \"user\")) boundary = index;\n    break;\n  }\n  return boundary;\n}\n\nfunction compactionFileLists(\n  entries: ReadonlyArray<ProjectedEntry>,\n  boundary: number,\n  branchEntries: ReadonlyArray<{ type: string; details?: unknown }>,\n) {\n  const read = new Set<string>();\n  const modified = new Set<string>();\n  const previous = branchEntries.findLast((entry) => entry.type === \"compaction\");\n  const details = previous?.details as { readFiles?: unknown; modifiedFiles?: unknown } | undefined;\n  if (Array.isArray(details?.readFiles)) for (const file of details.readFiles) if (typeof file === \"string\") read.add(file);\n  if (Array.isArray(details?.modifiedFiles)) for (const file of details.modifiedFiles) if (typeof file === \"string\") modified.add(file);\n  const add = (name: unknown, args: unknown) => {\n    const path = (args as { path?: unknown } | undefined)?.path;\n    if (typeof path !== \"string\" || path.length === 0) return;\n    if (name === \"read\") read.add(path);\n    if (name === \"write\" || name === \"edit\") modified.add(path);\n  };\n  for (const entry of entries.slice(0, boundary)) {\n    for (const message of entry.messages as Array<Record<string, any>>) {\n      if (message.role === \"toolResult\") for (const call of message.nestedCalls?.calls ?? []) add(call.name, call.arguments);\n      if (message.role !== \"assistant\" || !Array.isArray(message.content)) continue;\n      for (const block of message.content) if (block?.type === \"toolCall\") add(block.name, block.arguments);\n    }\n  }\n  const readFiles = [...read].filter((file) => !modified.has(file)).sort();\n  const modifiedFiles = [...modified].sort();\n  const sections: string[] = [];\n  if (readFiles.length > 0) sections.push(`<read-files>\\n${readFiles.join(\"\\n\")}\\n</read-files>`);\n  if (modifiedFiles.length > 0) sections.push(`<modified-files>\\n${modifiedFiles.join(\"\\n\")}\\n</modified-files>`);\n  return { readFiles, modifiedFiles, text: sections.length === 0 ? \"\" : `\\n\\n${sections.join(\"\\n\\n\")}` };\n}\n\nfunction registerT3CacheCompaction(pi: ExtensionAPI) {\n  if (process.env[\"T3_GATEWAY_PROVIDER\"] === undefined) return;\n  let lastRequest: unknown;\n\n  pi.on(\"before_provider_request\", (event, ctx) => {\n    if (isManagedModel(ctx.model)) lastRequest = event.payload;\n  });\n\n  pi.on(\"session_before_compact\", async (event, ctx) => {\n    const model = ctx.model;\n    const previous = lastRequest;\n    if (!isManagedModel(model) || previous === undefined || event.signal.aborted) return;\n    const projection = ctx.sessionManager.buildSessionProjection();\n    const entries = projection.entries as unknown as ProjectedEntry[];\n    const boundary = keptBoundaryIndex(entries, event.preparation.firstKeptEntryId);\n    if (boundary === undefined) return;\n    const instruction = event.customInstructions\n      ? `${COMPACTION_INSTRUCTION}\\n\\nAdditional focus: ${event.customInstructions}`\n      : COMPACTION_INSTRUCTION;\n    // chars/4 overestimates tokens, as Pi's own estimate does.\n    const promptTokens = event.preparation.tokensBefore + Math.ceil(instruction.length / 4);\n    const maxTokens = Math.min(model.maxTokens, model.contextWindow - promptTokens);\n    if (!(maxTokens >= COMPACTION_MIN_OUTPUT_TOKENS)) return;\n\n    const messages = [\n      ...convertToLlm(projection.messages),\n      { role: \"user\" as const, content: [{ type: \"text\" as const, text: instruction }], timestamp: Date.now() },\n    ];\n    const thinkingLevel = pi.getThinkingLevel();\n    let mismatch = false;\n    let response;\n    try {\n      response = await ctx.modelRegistry.streamSimple(model, { messages }, {\n        signal: event.signal,\n        maxTokens,\n        sessionId: ctx.sessionManager.getSessionId(),\n        ...(model.reasoning && thinkingLevel !== \"off\" ? { reasoning: thinkingLevel } : {}),\n        onPayload: (payload: unknown) => {\n          if (extendsRequest(previous, payload)) return undefined;\n          mismatch = true;\n          throw new Error(PREFIX_MISMATCH);\n        },\n      }).result();\n    } catch {\n      return event.signal.aborted ? { cancel: true } : undefined;\n    }\n    if (event.signal.aborted) return { cancel: true };\n    if (mismatch || response.stopReason !== \"stop\" || response.content.some((block) => block.type === \"toolCall\")) return;\n    const summary = response.content\n      .filter((block): block is { type: \"text\"; text: string } => block.type === \"text\")\n      .map((block) => block.text)\n      .join(\"\")\n      .trim();\n    if (summary.length === 0) return;\n    const files = compactionFileLists(entries, boundary, event.branchEntries);\n    return {\n      compaction: {\n        summary: summary + files.text,\n        firstKeptEntryId: entries[boundary]!.sourceEntry.id,\n        tokensBefore: event.preparation.tokensBefore,\n        usage: response.usage,\n        details: { readFiles: files.readFiles, modifiedFiles: files.modifiedFiles },\n      },\n    };\n  });\n}\n";
/// `COMPACTION_KEEP_TURNS` embedded in the snippet.
pub const COMPACTION_KEEP_TURNS: usize = PI_T3_COMPACTION_KEEP_TURNS;
/// `COMPACTION_MIN_OUTPUT_TOKENS` embedded in the snippet.
pub const COMPACTION_MIN_OUTPUT_TOKENS: usize = PI_T3_COMPACTION_MIN_OUTPUT_TOKENS;
/// `COMPACTION_INSTRUCTION` embedded in the snippet.
pub const COMPACTION_INSTRUCTION: &str = PI_T3_COMPACTION_INSTRUCTION;
/// `PREFIX_MISMATCH` embedded in the snippet.
pub const PREFIX_MISMATCH: &str = "t3-compaction-prefix-mismatch";

/// Inline `model` shape used by the Pi snippet (`provider`, `api`, `id`, `reasoning`,
/// `contextWindow`, `maxTokens`).
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub provider: String,
    pub api: String,
    pub id: String,
    pub reasoning: bool,
    pub context_window: i64,
    pub max_tokens: i64,
}

/// `event.signal` (`AbortSignal`).
#[derive(Debug, Clone)]
pub struct AbortSignal {
    aborted: Arc<AtomicBool>,
}

impl Default for AbortSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl AbortSignal {
    pub fn new() -> Self {
        Self {
            aborted: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn abort(&self) {
        self.aborted.store(true, Ordering::SeqCst);
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }
}

/// `event.preparation` inline shape.
#[derive(Debug, Clone, PartialEq)]
pub struct CompactPreparation {
    pub first_kept_entry_id: String,
    pub tokens_before: i64,
}

/// `event` passed to `session_before_compact`.
#[derive(Debug, Clone)]
pub struct CompactEvent {
    pub preparation: CompactPreparation,
    pub branch_entries: Vec<Value>,
    pub custom_instructions: Option<String>,
    pub signal: AbortSignal,
}

/// `ProjectedEntry`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedEntry {
    pub source_entry: Value,
    pub messages: Vec<Value>,
}

/// Inline `request` options passed to `ctx.modelRegistry.streamSimple`.
pub struct StreamSimpleRequest {
    pub signal: AbortSignal,
    pub max_tokens: i64,
    pub session_id: String,
    pub reasoning: Option<String>,
    pub on_payload: Arc<dyn Fn(Value) -> Result<Option<Value>, String> + Send + Sync>,
}

/// Inline response shape from `streamSimple(...).result()`.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamSimpleResponse {
    pub stop_reason: String,
    pub content: Vec<Value>,
    pub usage: Value,
}

/// `ctx` passed to `session_before_compact`.
pub struct CompactionContext {
    pub model: Option<Model>,
    pub entries: Vec<ProjectedEntry>,
    pub messages: Vec<Value>,
    pub session_id: String,
    #[allow(clippy::type_complexity)]
    pub stream_simple: Arc<
        dyn Fn(
                Model,
                Vec<Value>,
                StreamSimpleRequest,
            )
                -> Pin<Box<dyn Future<Output = Result<StreamSimpleResponse, String>> + Send>>
            + Send
            + Sync,
    >,
}

/// `ExtensionAPI` surface used by `registerT3CacheCompaction`.
pub trait ExtensionApi: Send + Sync {
    fn on_before_provider_request(&self, handler: Arc<dyn Fn(Value, Option<Model>) + Send + Sync>);
    #[allow(clippy::type_complexity)]
    fn on_session_before_compact(
        &self,
        handler: Arc<
            dyn Fn(CompactEvent, CompactionContext) -> Pin<Box<dyn Future<Output = Value> + Send>>
                + Send
                + Sync,
        >,
    );
    fn get_thinking_level(&self) -> String;
}

/// `isManagedModel`.
pub fn is_managed_model(model: Option<&Model>, gateway_provider_env: Option<&str>) -> bool {
    match (model, gateway_provider_env) {
        (Some(model), Some(provider)) => {
            model.provider == provider && model.api == "openai-completions"
        }
        _ => false,
    }
}

/// `requestShape`: output caps do not enter the prompt, so they are dropped.
pub fn request_shape(payload: &Value) -> String {
    let Some(object) = payload.as_object() else {
        return "{}".to_string();
    };
    let mut rest = serde_json::Map::new();
    for (key, value) in object {
        if key == "messages" || key == "max_tokens" || key == "max_completion_tokens" {
            continue;
        }
        rest.insert(key.clone(), value.clone());
    }
    serde_json::to_string(&Value::Object(rest)).unwrap_or_default()
}

/// `extendsRequest`.
pub fn extends_request(previous: &Value, next: &Value) -> bool {
    let (Some(before), Some(after)) = (previous.as_object(), next.as_object()) else {
        return false;
    };
    let (Some(prefix), Some(messages)) = (
        before.get("messages").and_then(Value::as_array),
        after.get("messages").and_then(Value::as_array),
    ) else {
        return false;
    };
    if messages.len() <= prefix.len() {
        return false;
    }
    if request_shape(previous) != request_shape(next) {
        return false;
    }
    prefix.iter().enumerate().all(|(index, message)| {
        serde_json::to_string(message).ok() == serde_json::to_string(&messages[index]).ok()
    })
}

fn message_role(message: &Value) -> Option<&str> {
    message.get("role").and_then(Value::as_str)
}

/// `keptBoundaryIndex`.
pub fn kept_boundary_index(entries: &[ProjectedEntry], pi_kept_id: &str) -> Option<usize> {
    let pi_index = entries.iter().position(|entry| {
        entry.source_entry.get("id").and_then(Value::as_str) == Some(pi_kept_id)
    })?;
    let mut turns = 0usize;
    let mut boundary: Option<usize> = None;
    for index in ((pi_index + 1)..entries.len()).rev() {
        if !entries[index]
            .messages
            .iter()
            .any(|message| message_role(message) == Some("assistant"))
        {
            continue;
        }
        turns += 1;
        boundary = Some(index);
        if turns == COMPACTION_KEEP_TURNS {
            break;
        }
    }
    let Some(mut boundary) = boundary else {
        return Some(pi_index);
    };
    for index in ((pi_index + 1)..boundary).rev() {
        let messages = &entries[index].messages;
        if messages.is_empty() {
            continue;
        }
        if messages
            .iter()
            .any(|message| message_role(message) == Some("user"))
        {
            boundary = index;
        }
        break;
    }
    Some(boundary)
}

fn add_tool_path(
    name: Option<&str>,
    arguments: Option<&Value>,
    read: &mut BTreeSet<String>,
    modified: &mut BTreeSet<String>,
) {
    let Some(path) = arguments
        .and_then(Value::as_object)
        .and_then(|object| object.get("path"))
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
    else {
        return;
    };
    match name {
        Some("read") => {
            read.insert(path.to_string());
        }
        Some("write") | Some("edit") => {
            modified.insert(path.to_string());
        }
        _ => {}
    }
}

/// `compactionFileLists`; returns `(read_files, modified_files, text)`.
pub fn compaction_file_lists(
    entries: &[ProjectedEntry],
    boundary: usize,
    branch_entries: &[Value],
) -> (Vec<String>, Vec<String>, String) {
    let mut read: BTreeSet<String> = BTreeSet::new();
    let mut modified: BTreeSet<String> = BTreeSet::new();
    let previous = branch_entries
        .iter()
        .rev()
        .find(|entry| entry.get("type").and_then(Value::as_str) == Some("compaction"));
    if let Some(details) = previous
        .and_then(|entry| entry.get("details"))
        .and_then(Value::as_object)
    {
        if let Some(files) = details.get("readFiles").and_then(Value::as_array) {
            for file in files {
                if let Some(file) = file.as_str() {
                    read.insert(file.to_string());
                }
            }
        }
        if let Some(files) = details.get("modifiedFiles").and_then(Value::as_array) {
            for file in files {
                if let Some(file) = file.as_str() {
                    modified.insert(file.to_string());
                }
            }
        }
    }
    for entry in &entries[..boundary.min(entries.len())] {
        for message in &entry.messages {
            if message_role(message) == Some("toolResult")
                && let Some(calls) = message
                    .get("nestedCalls")
                    .and_then(|nested| nested.get("calls"))
                    .and_then(Value::as_array)
            {
                for call in calls {
                    add_tool_path(
                        call.get("name").and_then(Value::as_str),
                        call.get("arguments"),
                        &mut read,
                        &mut modified,
                    );
                }
            }
            if message_role(message) != Some("assistant") {
                continue;
            }
            let Some(blocks) = message.get("content").and_then(Value::as_array) else {
                continue;
            };
            for block in blocks {
                if block.get("type").and_then(Value::as_str) == Some("toolCall") {
                    add_tool_path(
                        block.get("name").and_then(Value::as_str),
                        block.get("arguments"),
                        &mut read,
                        &mut modified,
                    );
                }
            }
        }
    }
    let read_files: Vec<String> = read
        .into_iter()
        .filter(|file| !modified.contains(file))
        .collect();
    let modified_files: Vec<String> = modified.into_iter().collect();
    let mut sections: Vec<String> = Vec::new();
    if !read_files.is_empty() {
        sections.push(format!(
            "<read-files>\n{}\n</read-files>",
            read_files.join("\n")
        ));
    }
    if !modified_files.is_empty() {
        sections.push(format!(
            "<modified-files>\n{}\n</modified-files>",
            modified_files.join("\n")
        ));
    }
    let text = if sections.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", sections.join("\n\n"))
    };
    (read_files, modified_files, text)
}

fn text_length_utf16(value: &str) -> i64 {
    value.encode_utf16().count() as i64
}

async fn handle_session_before_compact(
    event: CompactEvent,
    ctx: CompactionContext,
    gateway_provider_env: Option<&str>,
    last_request: Arc<Mutex<Option<Value>>>,
    thinking_level: String,
) -> Value {
    let model = ctx.model.clone();
    let previous = last_request
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    if !is_managed_model(model.as_ref(), gateway_provider_env)
        || previous.is_none()
        || event.signal.is_aborted()
    {
        return Value::Null;
    }
    let Some(model) = model else {
        return Value::Null;
    };
    let Some(previous) = previous else {
        return Value::Null;
    };
    let entries = ctx.entries.clone();
    let Some(boundary) = kept_boundary_index(&entries, &event.preparation.first_kept_entry_id)
    else {
        return Value::Null;
    };
    let instruction = match event.custom_instructions.as_deref() {
        Some(custom) => format!("{COMPACTION_INSTRUCTION}\n\nAdditional focus: {custom}"),
        None => COMPACTION_INSTRUCTION.to_string(),
    };
    let prompt_tokens = event.preparation.tokens_before + (text_length_utf16(&instruction) + 3) / 4;
    let max_tokens = model.max_tokens.min(model.context_window - prompt_tokens);
    if max_tokens < COMPACTION_MIN_OUTPUT_TOKENS as i64 {
        return Value::Null;
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64;
    let mut messages = ctx.messages.clone();
    messages.push(json!({
        "role": "user",
        "content": [{ "type": "text", "text": instruction }],
        "timestamp": timestamp,
    }));
    let mismatch = Arc::new(AtomicBool::new(false));
    let previous_for_payload = previous.clone();
    let mismatch_for_payload = Arc::clone(&mismatch);
    let on_payload: Arc<dyn Fn(Value) -> Result<Option<Value>, String> + Send + Sync> =
        Arc::new(move |payload| {
            if extends_request(&previous_for_payload, &payload) {
                return Ok(None);
            }
            mismatch_for_payload.store(true, Ordering::SeqCst);
            Err(PREFIX_MISMATCH.to_string())
        });
    let reasoning = (model.reasoning && thinking_level != "off").then(|| thinking_level.clone());
    let signal = event.signal.clone();
    let response = {
        let request = StreamSimpleRequest {
            signal: event.signal.clone(),
            max_tokens,
            session_id: ctx.session_id.clone(),
            reasoning,
            on_payload,
        };
        let model_for_stream = model.clone();
        let messages_for_stream = messages.clone();
        let future = (ctx.stream_simple)(model_for_stream, messages_for_stream, request);
        match future.await {
            Ok(response) => response,
            Err(_) => {
                return if signal.is_aborted() {
                    json!({ "cancel": true })
                } else {
                    Value::Null
                };
            }
        }
    };
    if event.signal.is_aborted() {
        return json!({ "cancel": true });
    }
    if mismatch.load(Ordering::SeqCst)
        || response.stop_reason != "stop"
        || response
            .content
            .iter()
            .any(|block| block.get("type").and_then(Value::as_str) == Some("toolCall"))
    {
        return Value::Null;
    }
    let summary = response
        .content
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("")
        .trim()
        .to_string();
    if summary.is_empty() {
        return Value::Null;
    }
    let (read_files, modified_files, files_text) =
        compaction_file_lists(&entries, boundary, &event.branch_entries);
    let first_kept_entry_id = entries
        .get(boundary)
        .and_then(|entry| entry.source_entry.get("id"))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "compaction": {
            "summary": format!("{summary}{files_text}"),
            "firstKeptEntryId": first_kept_entry_id,
            "tokensBefore": event.preparation.tokens_before,
            "usage": response.usage,
            "details": {
                "readFiles": read_files,
                "modifiedFiles": modified_files,
            },
        },
    })
}

/// `registerT3CacheCompaction`.
#[allow(clippy::type_complexity)]
pub fn register_t3_cache_compaction(pi: Arc<dyn ExtensionApi>, gateway_provider_env: Option<&str>) {
    let Some(provider) = gateway_provider_env.map(str::to_string) else {
        return;
    };
    let last_request: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let before_provider = provider.clone();
    let before_last = Arc::clone(&last_request);
    let before: Arc<dyn Fn(Value, Option<Model>) + Send + Sync> =
        Arc::new(move |payload, model| {
            if is_managed_model(model.as_ref(), Some(&before_provider)) {
                *before_last
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(payload);
            }
        });
    pi.on_before_provider_request(before);
    let compact_provider = provider;
    let compact_last = last_request;
    let compact_pi = Arc::clone(&pi);
    let compact: Arc<
        dyn Fn(CompactEvent, CompactionContext) -> Pin<Box<dyn Future<Output = Value> + Send>>
            + Send
            + Sync,
    > = Arc::new(move |event, ctx| {
        let provider = compact_provider.clone();
        let last = Arc::clone(&compact_last);
        let thinking_level = compact_pi.get_thinking_level();
        Box::pin(async move {
            handle_session_before_compact(event, ctx, Some(&provider), last, thinking_level).await
        })
    });
    pi.on_session_before_compact(compact);
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::type_complexity
)]
mod tests {
    use super::*;
    use crate::server_gateway_extension_source::T3_GATEWAY_PROVIDER_ENV;
    use pretty_assertions::assert_eq;

    struct TestPi {
        before: Mutex<Option<Arc<dyn Fn(Value, Option<Model>) + Send + Sync>>>,
        compact: Mutex<
            Option<
                Arc<
                    dyn Fn(
                            CompactEvent,
                            CompactionContext,
                        ) -> Pin<Box<dyn Future<Output = Value> + Send>>
                        + Send
                        + Sync,
                >,
            >,
        >,
        thinking_level: String,
    }

    impl TestPi {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                before: Mutex::new(None),
                compact: Mutex::new(None),
                thinking_level: "low".to_string(),
            })
        }
    }

    impl ExtensionApi for TestPi {
        fn on_before_provider_request(
            &self,
            handler: Arc<dyn Fn(Value, Option<Model>) + Send + Sync>,
        ) {
            *self.before.lock().unwrap() = Some(handler);
        }

        fn on_session_before_compact(
            &self,
            handler: Arc<
                dyn Fn(
                        CompactEvent,
                        CompactionContext,
                    ) -> Pin<Box<dyn Future<Output = Value> + Send>>
                    + Send
                    + Sync,
            >,
        ) {
            *self.compact.lock().unwrap() = Some(handler);
        }

        fn get_thinking_level(&self) -> String {
            self.thinking_level.clone()
        }
    }

    const SECRET: &str = "sk-test-authored-fixture-only";

    fn managed_model() -> Model {
        Model {
            provider: "t3-local".to_string(),
            api: "openai-completions".to_string(),
            id: "GLM".to_string(),
            reasoning: true,
            context_window: 100_000,
            max_tokens: 32_768,
        }
    }

    fn tool_call(name: &str, path: &str) -> Value {
        json!({
            "role": "assistant",
            "content": [{
                "type": "toolCall",
                "id": format!("{name}-{path}"),
                "name": name,
                "arguments": { "path": path },
            }],
        })
    }

    fn entry(id: &str, messages: Vec<Value>) -> ProjectedEntry {
        ProjectedEntry {
            source_entry: json!({ "id": id, "type": "message" }),
            messages,
        }
    }

    fn entries() -> Vec<ProjectedEntry> {
        vec![
            entry("sys", vec![json!({ "role": "system" })]),
            entry(
                "u1",
                vec![json!({ "role": "user", "content": "Build it. No new dependencies." })],
            ),
            entry("a1", vec![tool_call("read", "src/a.ts")]),
            entry("r1", vec![json!({ "role": "toolResult" })]),
            entry("a2", vec![tool_call("edit", "src/b.ts")]),
            entry(
                "r2",
                vec![json!({
                    "role": "toolResult",
                    "content": format!("credential: {SECRET}"),
                })],
            ),
            entry("u2", vec![json!({ "role": "user", "content": "Status?" })]),
            entry(
                "a3",
                vec![json!({
                    "role": "assistant",
                    "content": [{ "type": "text", "text": "Halfway." }],
                })],
            ),
        ]
    }

    fn transcript(entries: &[ProjectedEntry]) -> Vec<Value> {
        entries
            .iter()
            .flat_map(|entry| entry.messages.iter().cloned())
            .collect()
    }

    fn payload_for(messages: &[Value], reasoning: Option<&str>, max_tokens: Option<i64>) -> Value {
        let mapped: Vec<Value> = messages
            .iter()
            .map(|message| {
                let mut object = serde_json::Map::new();
                object.insert("role".to_string(), message["role"].clone());
                if let Some(content) = message.get("content") {
                    object.insert("content".to_string(), content.clone());
                }
                Value::Object(object)
            })
            .collect();
        let mut payload = serde_json::Map::new();
        payload.insert("model".to_string(), json!("GLM"));
        payload.insert("messages".to_string(), Value::Array(mapped));
        payload.insert("tools".to_string(), json!([{ "name": "read" }]));
        if let Some(reasoning) = reasoning {
            payload.insert("reasoning_effort".to_string(), json!(reasoning));
        }
        if let Some(max_tokens) = max_tokens {
            payload.insert("max_completion_tokens".to_string(), json!(max_tokens));
        }
        Value::Object(payload)
    }

    #[derive(Default)]
    struct CompactOptions {
        model: Option<Model>,
        /// `None`: default recorded payload; `Some(None)`: no recorded request; `Some(Some(v))`: explicit.
        recorded: Option<Option<Value>>,
        tokens_before: Option<i64>,
        reply: Option<Vec<Value>>,
    }

    async fn compact_with(options: CompactOptions) -> (Value, Vec<(Value, i64)>) {
        let pi = TestPi::new();
        register_t3_cache_compaction(Arc::clone(&pi) as Arc<dyn ExtensionApi>, Some("t3-local"));
        let model = options.model.unwrap_or_else(managed_model);
        let entries = entries();
        let transcript = transcript(&entries);
        let recorded = match options.recorded {
            None => Some(payload_for(&transcript, Some("low"), Some(1_000))),
            Some(recorded) => recorded,
        };
        if let Some(recorded) = recorded {
            let before = pi.before.lock().unwrap().clone().expect("before handler");
            before(recorded, Some(model.clone()));
        }
        let sent: Arc<Mutex<Vec<(Value, i64)>>> = Arc::new(Mutex::new(Vec::new()));
        let reply = options.reply.unwrap_or_else(|| {
            vec![
                json!({ "type": "thinking", "text": "hmm" }),
                json!({ "type": "text", "text": "## Goal\nShip it." }),
            ]
        });
        let sent_for_stream = Arc::clone(&sent);
        let ctx = CompactionContext {
            model: Some(model),
            entries: entries.clone(),
            messages: transcript,
            session_id: "session-1".to_string(),
            stream_simple: Arc::new(move |_model, messages, request| {
                let sent = Arc::clone(&sent_for_stream);
                let reply = reply.clone();
                Box::pin(async move {
                    let payload = payload_for(
                        &messages,
                        request.reasoning.as_deref(),
                        Some(request.max_tokens),
                    );
                    if (request.on_payload)(payload.clone()).is_err() {
                        return Ok(StreamSimpleResponse {
                            stop_reason: "error".to_string(),
                            content: Vec::new(),
                            usage: json!({}),
                        });
                    }
                    sent.lock().unwrap().push((payload, request.max_tokens));
                    Ok(StreamSimpleResponse {
                        stop_reason: "stop".to_string(),
                        content: reply,
                        usage: json!({ "cacheRead": 39_936 }),
                    })
                })
            }),
        };
        let event = CompactEvent {
            preparation: CompactPreparation {
                first_kept_entry_id: "a1".to_string(),
                tokens_before: options.tokens_before.unwrap_or(40_000),
            },
            branch_entries: vec![json!({
                "type": "compaction",
                "details": { "readFiles": ["old.ts"], "modifiedFiles": ["src/a.ts"] },
            })],
            custom_instructions: Some("Focus on tests.".to_string()),
            signal: AbortSignal::new(),
        };
        let compact = pi.compact.lock().unwrap().clone().expect("compact handler");
        let result = compact(event, ctx).await;
        let sent = sent.lock().unwrap().clone();
        (result, sent)
    }

    #[tokio::test]
    async fn sends_the_last_request_plus_one_instruction_and_keeps_the_latest_turns() {
        let (result, sent) = compact_with(CompactOptions::default()).await;
        assert_eq!(sent.len(), 1);
        let (payload, max_tokens) = &sent[0];
        let transcript_messages = transcript(&entries());
        let expected_messages = payload_for(&transcript_messages, Some("low"), None);
        let sent_messages = payload["messages"].as_array().unwrap();
        assert_eq!(
            &sent_messages[..sent_messages.len() - 1],
            expected_messages["messages"].as_array().unwrap().as_slice()
        );
        assert_eq!(
            sent_messages.last().unwrap(),
            &json!({
                "role": "user",
                "content": [{
                    "type": "text",
                    "text": format!("{PI_T3_COMPACTION_INSTRUCTION}\n\nAdditional focus: Focus on tests."),
                }],
            })
        );
        assert_eq!(payload["reasoning_effort"], json!("low"));
        assert!(*max_tokens >= 8_192);
        assert_eq!(result["compaction"]["firstKeptEntryId"], json!("a2"));
        assert_eq!(
            result["compaction"]["details"],
            json!({ "readFiles": ["old.ts"], "modifiedFiles": ["src/a.ts"] })
        );
        assert_eq!(
            result["compaction"]["summary"],
            json!(
                "## Goal\nShip it.\n\n<read-files>\nold.ts\n</read-files>\n\n<modified-files>\nsrc/a.ts\n</modified-files>"
            )
        );
        assert_eq!(
            result["compaction"]["usage"],
            json!({ "cacheRead": 39_936 })
        );
    }

    #[tokio::test]
    async fn preserves_exact_continuation_state_without_copying_a_secret_into_the_summary() {
        assert!(PI_T3_COMPACTION_INSTRUCTION.contains("Never include secrets"));
        let reply = vec![json!({
            "type": "text",
            "text": "## Goal\nFix parsing.\n\n## Progress\n### In Progress\n- [ ] Fix `JSON.parse` in src/parser.ts\n\n### Blocked\n- `TypeError: choices[0] is undefined` at src/parser.ts:42\n\n## Next Steps\n1. Add the regression fixture; do not rerun the successful edit in src/a.ts.",
        })];
        let (result, sent) = compact_with(CompactOptions {
            reply: Some(reply),
            ..CompactOptions::default()
        })
        .await;
        let summary = result["compaction"]["summary"].as_str().unwrap();
        assert!(summary.contains(
            "## Next Steps\n1. Add the regression fixture; do not rerun the successful edit in src/a.ts."
        ));
        assert!(summary.contains("TypeError: choices[0] is undefined"));
        assert!(summary.contains("<modified-files>\nsrc/a.ts\n</modified-files>"));
        assert!(sent[0].0.to_string().contains(SECRET));
        assert!(!summary.contains(SECRET));
        assert_eq!(result["compaction"]["firstKeptEntryId"], json!("a2"));
        assert_eq!(sent[0].0["tools"], json!([{ "name": "read" }]));
        assert!(result["compaction"].get("toolCalls").is_none());
    }

    #[tokio::test]
    async fn leaves_another_providers_model_to_pis_compaction() {
        let (result, sent) = compact_with(CompactOptions {
            model: Some(Model {
                provider: "openrouter".to_string(),
                ..managed_model()
            }),
            ..CompactOptions::default()
        })
        .await;
        assert_eq!(result, Value::Null);
        assert_eq!(sent.len(), 0);
    }

    #[tokio::test]
    async fn leaves_a_process_with_no_recorded_request_to_pis_compaction() {
        let (result, sent) = compact_with(CompactOptions {
            recorded: Some(None),
            ..CompactOptions::default()
        })
        .await;
        assert_eq!(result, Value::Null);
        assert_eq!(sent.len(), 0);
    }

    #[tokio::test]
    async fn leaves_a_rendered_request_that_does_not_extend_the_recorded_one_to_pis_compaction() {
        let transcript_messages = transcript(&entries());
        let (result, sent) = compact_with(CompactOptions {
            recorded: Some(Some(payload_for(
                &transcript_messages[..3],
                Some("high"),
                None,
            ))),
            ..CompactOptions::default()
        })
        .await;
        assert_eq!(result, Value::Null);
        assert_eq!(sent.len(), 0);
    }

    #[tokio::test]
    async fn leaves_too_little_room_for_the_summary_to_pis_compaction() {
        let (result, sent) = compact_with(CompactOptions {
            tokens_before: Some(95_000),
            ..CompactOptions::default()
        })
        .await;
        assert_eq!(result, Value::Null);
        assert_eq!(sent.len(), 0);
    }

    #[tokio::test]
    async fn leaves_a_summary_that_calls_a_tool_to_pis_compaction() {
        let (result, sent) = compact_with(CompactOptions {
            reply: Some(vec![json!({ "type": "toolCall" })]),
            ..CompactOptions::default()
        })
        .await;
        assert_eq!(result, Value::Null);
        assert_eq!(sent.len(), 1);
    }

    #[test]
    fn snippet_embeds_the_exact_instruction_and_constants() {
        let encoded_instruction = serde_json::to_string(&PI_T3_COMPACTION_INSTRUCTION).unwrap();
        assert!(PI_T3_CACHE_COMPACTION_SNIPPET.contains(&format!(
            "const COMPACTION_KEEP_TURNS = {PI_T3_COMPACTION_KEEP_TURNS};"
        )));
        assert!(PI_T3_CACHE_COMPACTION_SNIPPET.contains(&format!(
            "const COMPACTION_MIN_OUTPUT_TOKENS = {PI_T3_COMPACTION_MIN_OUTPUT_TOKENS};"
        )));
        assert!(PI_T3_CACHE_COMPACTION_SNIPPET.contains(&format!(
            "const COMPACTION_INSTRUCTION = {encoded_instruction};"
        )));
        assert!(
            PI_T3_CACHE_COMPACTION_SNIPPET
                .contains(&format!("const PREFIX_MISMATCH = \"{PREFIX_MISMATCH}\";"))
        );
        assert!(PI_T3_CACHE_COMPACTION_SNIPPET.contains(&format!(
            "process.env[{}]",
            serde_json::to_string(T3_GATEWAY_PROVIDER_ENV).unwrap()
        )));
        assert!(
            PI_T3_CACHE_COMPACTION_SNIPPET
                .contains("function registerT3CacheCompaction(pi: ExtensionAPI)")
        );
    }
}
