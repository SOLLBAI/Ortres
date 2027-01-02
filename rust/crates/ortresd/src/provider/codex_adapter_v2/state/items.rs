//! The native items of a turn, other than its texts, as nodes and turn items.

use std::sync::Arc;

use ortres_provider::adapter_event::{
    BackgroundWorkUpdated, CommandOutputDelta, PlanUpdated, ProviderAdapterV2Event, TurnItemUpdated,
};
use ortres_provider::codex_approvals::{FileUpdateChange, PatchChangeKind, codex_multi_file_patch};
use ortres_provider::codex_items::{
    codex_item_status, codex_plan_step_status, is_persistent_codex_dynamic_tool, non_empty_text,
    provider_turn_status_to_terminal, trim_text, web_search_patterns,
};
use ortres_provider::codex_tool_output::{
    codex_dynamic_tool_output, codex_mcp_app_resource_uri, codex_mcp_tool_output,
};
use ortres_provider::codex_tool_presentation::codex_mcp_tool_presentation;
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_provider::text_delta_coalescer::ProviderTextDeltaUpdate;
use ortres_provider::tool_activity::{
    COMPUTER_USE_TOOL_SOURCE, dynamic_tool_surface, dynamic_tool_title,
};
use ortres_shared::generated_image_markdown::append_generated_image_embeds;
use ortres_store::tool_output_attachments::MCP_APP_OUTPUT_KEY;
use serde_json::{Map, Value, json};
use tokio::task::AbortHandle;

use super::super::{CODEX_PROVIDER, now_iso, timestamp_from_ms};
use super::{ActiveTurn, Events, State, is_final_answer, node_updated, text_of, turn_item_updated};

/// The `imageTurns` state of one turn.
#[derive(Default)]
pub(super) struct ImageWork {
    /// What Codex said of each image it generates, by native item id.
    running: Map<String, Value>,
    /// The files of finished images the reply does not show yet.
    saved: Vec<(String, String)>,
    pending: bool,
    /// The native id and the text of the reply that the images are added to.
    pub answer: Option<(String, String)>,
}

/// An MCP app that a finished tool call shows, to read from its server.
pub struct McpAppCapture {
    pub native_turn_id: String,
    pub native_thread_id: Option<String>,
    pub thread_id: String,
    pub item: Value,
    pub resource_uri: String,
}

fn present(value: &Value) -> bool {
    !value.is_null()
}

fn item_id(item: &Value) -> &str {
    text_of(item, "id").unwrap_or_default()
}

/// `None` for a kind the app-server's schema does not know.
pub fn patch_change_kind(kind: &Value) -> Option<PatchChangeKind> {
    match text_of(kind, "type")? {
        "add" => Some(PatchChangeKind::Add),
        "delete" => Some(PatchChangeKind::Delete),
        "update" => Some(PatchChangeKind::Update {
            move_path: text_of(kind, "move_path").map(str::to_owned),
        }),
        _ => None,
    }
}

fn file_changes(item: &Value) -> Option<Vec<FileUpdateChange>> {
    item["changes"]
        .as_array()?
        .iter()
        .map(|change| {
            Some(FileUpdateChange {
                path: text_of(change, "path")?.to_owned(),
                kind: patch_change_kind(&change["kind"])?,
                diff: text_of(change, "diff")?.to_owned(),
            })
        })
        .collect()
}

fn file_change_record(change: &FileUpdateChange) -> Value {
    match &change.kind {
        PatchChangeKind::Add => json!({ "operation": "add", "path": change.path }),
        PatchChangeKind::Delete => json!({ "operation": "delete", "path": change.path }),
        PatchChangeKind::Update {
            move_path: Some(move_path),
        } if !move_path.is_empty() => {
            json!({ "operation": "update", "path": move_path, "oldPath": change.path })
        }
        PatchChangeKind::Update { .. } => json!({ "operation": "update", "path": change.path }),
    }
}

/// `projectCodexDynamicToolItem`, without the item's status.
fn dynamic_tool_projection(item: &Value) -> Map<String, Value> {
    let is_mcp = item["type"] == "mcpToolCall";
    let tool = text_of(item, "tool").unwrap_or_default();
    let (tool_name, mut projection) = if is_mcp {
        let href = |url: &str| reqwest::Url::parse(url).ok().map(String::from);
        let presentation = match json!(codex_mcp_tool_presentation(item, &href)) {
            Value::Object(presentation) => presentation,
            _ => Map::new(),
        };
        let server = text_of(item, "server").unwrap_or_default();
        (format!("{server}.{tool}"), presentation)
    } else {
        let name = match trim_text(text_of(item, "namespace")) {
            Some(namespace) if tool.is_empty() => namespace,
            Some(namespace) => format!("{namespace}.{tool}"),
            None => tool.to_owned(),
        };
        (name, Map::new())
    };
    let arguments = &item["arguments"];
    let presented_title = projection.get("title").and_then(Value::as_str);
    if let Some(title) = dynamic_tool_title(Some(&tool_name), Some(arguments), presented_title) {
        projection.insert("title".to_owned(), json!(title));
    }
    if !projection.contains_key("toolSurface")
        && let Some(surface) = dynamic_tool_surface(Some(&tool_name), Some(arguments))
    {
        projection.insert("toolSurface".to_owned(), json!(surface));
    }
    let source_kind = projection
        .get("toolSource")
        .map_or(&Value::Null, |source| &source["kind"]);
    if projection.get("toolSurface") == Some(&json!("computer")) && source_kind != "computer" {
        projection.insert(
            "toolSource".to_owned(),
            json!({
                "key": COMPUTER_USE_TOOL_SOURCE.key,
                "name": COMPUTER_USE_TOOL_SOURCE.name,
                "kind": COMPUTER_USE_TOOL_SOURCE.kind,
            }),
        );
    }
    projection.insert("toolName".to_owned(), json!(tool_name));
    projection.insert("input".to_owned(), arguments.clone());
    let output = if is_mcp {
        codex_mcp_tool_output(item)
    } else {
        codex_dynamic_tool_output(item)
    };
    if let Some(output) = output {
        projection.insert("output".to_owned(), output);
    }
    projection
}

fn insert_all(record: &mut Value, fields: Map<String, Value>) {
    if let Some(record) = record.as_object_mut() {
        record.extend(fields);
    }
}

impl ActiveTurn {
    /// `buildCommandExecutionArtifacts`; `None` for a status the schema does not know.
    fn command(&mut self, item: &Value) -> Option<(Value, Value)> {
        let status = codex_item_status(text_of(item, "status")?)?;
        let statuses = (status.node, status.turn_item);
        let (node, mut turn_item) = self.command_as(item, statuses, status.completed, &now_iso());
        if present(&item["exitCode"]) {
            turn_item["exitCode"] = item["exitCode"].clone();
        }
        if self.context.wakes {
            turn_item["completionWake"] = json!("always");
        }
        Some((node, turn_item))
    }

    pub(super) fn command_as(
        &self,
        item: &Value,
        statuses: (&str, &str),
        completed: bool,
        updated_at: &str,
    ) -> (Value, Value) {
        let (node, mut turn_item) =
            self.context
                .item(item_id(item), "tool_call", statuses, completed, updated_at);
        turn_item["type"] = json!("command_execution");
        turn_item["input"] = item["command"].clone();
        if present(&item["aggregatedOutput"]) {
            turn_item["output"] = item["aggregatedOutput"].clone();
        }
        (node, turn_item)
    }

    /// `buildFileChangeArtifacts`.
    fn file_change(&mut self, item: &Value) -> Option<(Value, Value)> {
        let status = codex_item_status(text_of(item, "status")?)?;
        let changes = file_changes(item)?;
        let first = changes.first()?;
        let (node, mut turn_item) = self.context.item(
            item_id(item),
            "tool_call",
            (status.node, status.turn_item),
            status.completed,
            &now_iso(),
        );
        turn_item["type"] = json!("file_change");
        turn_item["fileName"] = json!(first.path);
        turn_item["diffStr"] = if changes.len() > 1 {
            json!(codex_multi_file_patch(&changes))
        } else {
            json!(first.diff)
        };
        turn_item["changes"] = changes.iter().map(file_change_record).collect();
        Some((node, turn_item))
    }

    /// `buildWebSearchArtifacts`.
    fn web_search(&mut self, item: &Value, status: &str, updated_at: &str) -> (Value, Value) {
        let (node, mut turn_item) = self.context.item(
            item_id(item),
            "tool_call",
            (status, status),
            status != "running",
            updated_at,
        );
        turn_item["type"] = json!("web_search");
        let patterns = web_search_patterns(item);
        if !patterns.is_empty() {
            turn_item["patterns"] = json!(patterns);
        }
        (node, turn_item)
    }

    /// `buildDynamicToolArtifacts`; `None` for a status the schema does not know.
    fn dynamic_tool(&mut self, item: &Value) -> Option<(Value, Value)> {
        let status = codex_item_status(text_of(item, "status")?)?;
        let (node, mut turn_item) = self.context.item(
            item_id(item),
            "tool_call",
            (status.node, status.turn_item),
            status.completed,
            &now_iso(),
        );
        turn_item["type"] = json!("dynamic_tool");
        insert_all(&mut turn_item, dynamic_tool_projection(item));
        Some((node, turn_item))
    }

    /// `emitCompactionItem`.
    fn emit_compaction(
        &mut self,
        events: &Events,
        native_item_id: &str,
        status: &str,
        updated_at: &str,
    ) {
        self.context
            .position(native_item_id, Some(updated_at.to_owned()));
        self.running_compactions.retain(|id| id != native_item_id);
        let running = status == "running";
        if running {
            self.running_compactions.push(native_item_id.to_owned());
        }
        let (_, mut turn_item) = self.context.item(
            native_item_id,
            "compaction",
            (status, status),
            !running,
            updated_at,
        );
        turn_item["nodeId"] = json!(self.context.node_id);
        turn_item["type"] = json!("compaction");
        turn_item["driver"] = json!(CODEX_PROVIDER);
        turn_item["title"] = json!(match status {
            "running" => "Compacting context",
            "completed" => "Context compacted",
            "failed" => "Context compaction failed",
            _ => "Context compaction stopped",
        });
        events.emit(turn_item_updated(turn_item));
    }

    /// Failed compaction can end the turn without item/completed.
    pub(super) fn settle_compactions(
        &mut self,
        events: &Events,
        turn_status: &str,
        completed_at: &str,
    ) {
        let status = provider_turn_status_to_terminal(turn_status).unwrap_or("failed");
        for native_item_id in std::mem::take(&mut self.running_compactions) {
            self.emit_compaction(events, &native_item_id, status, completed_at);
        }
    }

    /// `turnHasRetainedBackgroundWork`.
    pub(super) fn has_retained_work(&self) -> bool {
        !self.running_commands.is_empty()
            || !self.mcp_app_captures.is_empty()
            || !self.images.running.is_empty()
            || !self.images.saved.is_empty()
            || self
                .running_tools
                .values()
                .any(is_persistent_codex_dynamic_tool)
    }

    /// What Codex left running when its turn ended.
    pub(super) fn settle_tools(&mut self, events: &Events, turn_status: &str, completed_at: &str) {
        let stopped = matches!(turn_status, "interrupted" | "failed");
        if stopped {
            self.settle_commands(events, turn_status, completed_at);
            for (_, item, capture) in std::mem::take(&mut self.mcp_app_captures) {
                capture.abort();
                if let Some(records) = self.dynamic_tool(&item) {
                    events.emit_item(records);
                }
            }
        }
        // A completed turn does not establish whether an unfinished search succeeded.
        let status = if stopped { turn_status } else { "cancelled" };
        for (_, item) in std::mem::take(&mut self.running_web_searches) {
            events.emit_item(self.web_search(&item, status, completed_at));
        }
        // Yielded exec cells can start tools that never receive item/completed when functions.wait
        // terminates the cell. Persistent tools can outlive the root turn and must stay running.
        for (native_item_id, item) in std::mem::take(&mut self.running_tools) {
            if !stopped && is_persistent_codex_dynamic_tool(&item) {
                self.running_tools.insert(native_item_id, item);
                continue;
            }
            if let Some((mut node, mut turn_item)) = self.dynamic_tool(&item) {
                for record in [&mut node, &mut turn_item] {
                    record["status"] = json!(status);
                    record["completedAt"] = json!(completed_at);
                }
                turn_item["updatedAt"] = json!(completed_at);
                events.emit_item((node, turn_item));
            }
        }
    }

    /// `terminalizeRunningCommandItems`: Codex often ends a turn without item/completed for its
    /// commands, which must not stay running for ever.
    fn settle_commands(&mut self, events: &Events, status: &str, completed_at: &str) {
        for (_, item) in std::mem::take(&mut self.running_commands) {
            events.emit_item(self.command_as(&item, (status, status), true, completed_at));
        }
    }

    // Images.

    /// `emitImageWorkState`.
    fn emit_image_work_state(&mut self, events: &Events, pending: bool) {
        if self.images.pending == pending {
            return;
        }
        self.images.pending = pending;
        events.emit(ProviderAdapterV2Event::BackgroundWorkUpdated(
            BackgroundWorkUpdated {
                driver: CODEX_PROVIDER.to_owned(),
                provider_turn_id: self.context.provider_turn_id.clone(),
                pending,
            },
        ));
    }

    /// `emitImageGenerationItem`.
    fn emit_image_generation(&mut self, events: &Events, item: &Value, completed: bool) {
        let failed = item["status"] == "failed" || present(&item["failure"]);
        let mut arguments = Map::new();
        for (argument, field) in [
            ("prompt", "revisedPrompt"),
            ("transparent_background", "transparentBackground"),
        ] {
            if present(&item[field]) {
                arguments.insert(argument.to_owned(), item[field].clone());
            }
        }
        let records = self.dynamic_tool(&json!({
            "type": "dynamicToolCall",
            "id": item_id(item),
            "namespace": "image_gen",
            "tool": "imagegen",
            "status": match (completed, failed) {
                (false, _) => "inProgress",
                (true, true) => "failed",
                (true, false) => "completed",
            },
            "arguments": arguments,
        }));
        let Some((mut node, mut turn_item)) = records else {
            return;
        };
        turn_item["title"] = json!("Generate image");
        if completed {
            if item["status"] == "cancelled" {
                node["status"] = json!("cancelled");
                turn_item["status"] = json!("cancelled");
            }
            let mut output = json!({ "status": item["status"] });
            for field in ["savedPath", "failure"] {
                if present(&item[field]) {
                    output[field] = item[field].clone();
                }
            }
            turn_item["output"] = output;
        }
        events.emit_item((node, turn_item));
    }

    /// `projectGeneratedImages`: adds the saved images to the turn's reply.
    fn project_generated_images(&mut self, events: &Events) {
        let saved = std::mem::take(&mut self.images.saved);
        let Some((first_item_id, _)) = saved.first() else {
            return;
        };
        let (answer_id, answer) = match self.images.answer.clone() {
            Some(answer) => answer,
            None => (
                format!("generated-image-message:{first_item_id}"),
                String::new(),
            ),
        };
        let text =
            append_generated_image_embeds(&answer, saved.iter().map(|(_, path)| path.as_str()));
        if text != answer {
            self.agent_message(&answer_id, &text, true)
                .emit(events, true);
            self.images.answer = Some((answer_id, text));
        }
    }

    /// The images of a turn that ends: `clearImageWork` when it did not complete.
    pub(super) fn settle_images(&mut self, events: &Events, turn_completed: bool) {
        self.project_generated_images(events);
        if turn_completed {
            self.emit_image_work_state(events, !self.images.running.is_empty());
            return;
        }
        self.clear_image_work(events);
    }

    /// `clearImageWork`.
    pub(super) fn clear_image_work(&mut self, events: &Events) {
        for (_, mut item) in std::mem::take(&mut self.images.running) {
            item["status"] = json!("cancelled");
            self.emit_image_generation(events, &item, true);
        }
        self.emit_image_work_state(events, false);
        self.images = ImageWork::default();
    }

    // Plans.

    /// `resolvePlanId`.
    fn plan_id(&mut self, native_item_id: &str) -> String {
        let context = &self.context;
        self.plan_ids
            .entry(native_item_id.to_owned())
            .or_insert_with(|| {
                allocate::plan(
                    &context.thread_id,
                    context.run_id.as_deref(),
                    CODEX_PROVIDER,
                )
            })
            .clone()
    }

    /// The node, plan and turn item that `buildProposedPlanArtifacts` and
    /// `buildTodoListArtifacts` make; `content` is what the plan and its item share.
    fn emit_plan(
        &mut self,
        events: &Events,
        native_item_id: &str,
        (node_kind, plan_kind): (&str, &str),
        completed: bool,
        content: Map<String, Value>,
        item_only: Map<String, Value>,
    ) {
        let plan_id = self.plan_id(native_item_id);
        let status = if completed { "completed" } else { "running" };
        let (node, mut turn_item) = self.context.item(
            native_item_id,
            node_kind,
            (status, status),
            completed,
            &now_iso(),
        );
        let mut plan = json!({
            "id": plan_id,
            "threadId": self.context.thread_id,
            "runId": self.context.run_id,
            "nodeId": node["id"],
            "kind": plan_kind,
            // A finished proposal stays active until Implement consumes it.
            "status": "active",
        });
        insert_all(&mut plan, content.clone());
        turn_item["type"] = json!(plan_kind);
        turn_item["planId"] = json!(plan_id);
        insert_all(&mut turn_item, content);
        insert_all(&mut turn_item, item_only);
        events.emit(super::node_updated(node));
        events.emit(ProviderAdapterV2Event::PlanUpdated(PlanUpdated {
            driver: CODEX_PROVIDER.to_owned(),
            plan,
        }));
        events.emit(turn_item_updated(turn_item));
    }
}

fn fields(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(fields) => fields,
        _ => Map::new(),
    }
}

/// Hook output can carry terminal colour and title sequences; a notice only shows plain text.
fn plain_hook_text(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            plain.push(ch);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for next in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(next) = chars.next() {
                    if next == '\u{07}' {
                        break;
                    }
                    if next == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) | None => {}
        }
    }
    plain
}

impl State {
    /// `item/started`. Every item but reasoning reserves its position here.
    pub fn item_started(&mut self, payload: &Value) {
        let item = &payload["item"];
        let (Some(turn_id), Some(native_item_id), Some(item_type)) = (
            text_of(payload, "turnId"),
            text_of(item, "id"),
            text_of(item, "type"),
        ) else {
            return;
        };
        let Some(turn) = self.turns.active.get_mut(turn_id) else {
            return;
        };
        let context = Arc::clone(&turn.context);
        match item_type {
            "userMessage" => {
                self.child_user_message(&context, item, &payload["startedAtMs"]);
                return;
            }
            "subAgentActivity" => {
                self.child_activity_started(&context, item);
                return;
            }
            _ => {}
        }
        let started_at = timestamp_from_ms(&payload["startedAtMs"]);
        if item_type == "contextCompaction" {
            let started_at = started_at.unwrap_or_else(now_iso);
            turn.emit_compaction(&self.events, native_item_id, "running", &started_at);
            return;
        }
        self.recovered(turn_id);
        if item_type == "reasoning" {
            return;
        }
        let Some(turn) = self.turns.active.get_mut(turn_id) else {
            return;
        };
        turn.context.position(native_item_id, started_at);
        match item_type {
            "agentMessage" => self.note_agent_message(turn_id, native_item_id, item),
            "fileChange" => {
                let kinds = item["changes"].as_array().into_iter().flatten();
                turn.file_change_kinds.insert(
                    native_item_id.to_owned(),
                    kinds
                        .filter_map(|change| {
                            Some((
                                text_of(change, "path")?.to_owned(),
                                patch_change_kind(&change["kind"])?,
                            ))
                        })
                        .collect(),
                );
            }
            "imageGeneration" if self.interrupting.contains(turn_id) => {}
            "imageGeneration" => {
                turn.images
                    .running
                    .insert(native_item_id.to_owned(), item.clone());
                turn.emit_image_generation(&self.events, item, false);
                turn.emit_image_work_state(&self.events, true);
            }
            "commandExecution" => {
                if let Some(records) = turn.command(item) {
                    if records.1["status"] == "running" {
                        turn.running_commands
                            .insert(native_item_id.to_owned(), item.clone());
                    }
                    self.events.emit_item(records);
                    self.report_progress(&context, text_of(item, "command"));
                }
            }
            "mcpToolCall" | "dynamicToolCall" => {
                if let Some(records) = turn.dynamic_tool(item) {
                    if records.1["status"] == "running" {
                        turn.running_tools
                            .insert(native_item_id.to_owned(), item.clone());
                    }
                    let (_, shown) = &records;
                    let progress = text_of(shown, "title").or_else(|| text_of(shown, "toolName"));
                    let progress = progress.map(str::to_owned);
                    self.events.emit_item(records);
                    self.report_progress(&context, progress.as_deref());
                }
            }
            "webSearch" => {
                turn.running_web_searches
                    .insert(native_item_id.to_owned(), item.clone());
                let records = turn.web_search(item, "running", &now_iso());
                self.events.emit_item(records);
            }
            _ => {}
        }
    }

    /// `item/completed`. A tool call that shows an MCP app stays running until the caller has
    /// captured the app and called [`Self::mcp_app_captured`].
    pub fn item_completed(&mut self, payload: &Value) -> Option<McpAppCapture> {
        let item = &payload["item"];
        let item_type = text_of(item, "type")?;
        if item_type == "contextCompaction"
            && let Some(native_thread_id) = text_of(payload, "threadId")
        {
            self.threads_awaiting_context
                .insert(native_thread_id.to_owned());
        }
        let turn_id = text_of(payload, "turnId")?;
        let native_item_id = text_of(item, "id")?;
        let turn = self.turns.get_mut(turn_id)?;
        let context = Arc::clone(&turn.context);
        match item_type {
            "userMessage" => self.child_user_message(&context, item, &Value::Null),
            "collabAgentToolCall" => self.children_spawned(&context, item),
            "subAgentActivity" => self.child_activity_started(&context, item),
            "reasoning" => self.complete_reasoning(turn_id, native_item_id, item),
            "agentMessage" if item["delivery"] == "async" && item["questions"][0].is_object() => {
                self.ask_async_question(turn_id, native_item_id, item);
            }
            "agentMessage" => self.complete_agent_message(turn_id, native_item_id, item),
            "contextCompaction" => {
                let completed_at =
                    timestamp_from_ms(&payload["completedAtMs"]).unwrap_or_else(now_iso);
                turn.emit_compaction(&self.events, native_item_id, "completed", &completed_at);
            }
            "commandExecution" => {
                if turn.closed_command_ids.contains(native_item_id) {
                    return None;
                }
                let records = turn.command(item)?;
                turn.running_commands.shift_remove(native_item_id);
                // Its run stopped listening once the command settled.
                let late = turn.unknown_outcome_command_ids.remove(native_item_id);
                let user_stopped = self.user_stopped_commands.remove(native_item_id);
                let (node, turn_item) = records;
                self.events.emit(node_updated(node));
                self.events
                    .emit(ProviderAdapterV2Event::TurnItemUpdated(TurnItemUpdated {
                        driver: CODEX_PROVIDER.to_owned(),
                        turn_item,
                        session_scoped: late.then_some(true),
                    }));
                if !user_stopped {
                    self.offer_command_wake(turn_id, item);
                }
                self.release_settled_turn_if_idle(turn_id);
            }
            "mcpToolCall" | "dynamicToolCall" => {
                let records = turn.dynamic_tool(item)?;
                turn.running_tools.shift_remove(native_item_id);
                if let Some(resource_uri) = codex_mcp_app_resource_uri(item) {
                    return Some(McpAppCapture {
                        native_turn_id: turn_id.to_owned(),
                        native_thread_id: turn.context.native_thread_id().map(str::to_owned),
                        thread_id: turn.context.thread_id.clone(),
                        item: item.clone(),
                        resource_uri,
                    });
                }
                self.events.emit_item(records);
                self.release_settled_turn_if_idle(turn_id);
            }
            "fileChange" => {
                turn.file_change_kinds.remove(native_item_id);
                let records = turn.file_change(item)?;
                self.events.emit_item(records);
            }
            "webSearch" => {
                turn.running_web_searches.shift_remove(native_item_id);
                let records = turn.web_search(item, "completed", &now_iso());
                self.events.emit_item(records);
            }
            "plan" => {
                let final_text = text_of(item, "text").filter(|text| !text.is_empty());
                let (update, _) =
                    self.plan_deltas
                        .complete(turn_id, native_item_id, final_text, true);
                if let Some(update) = update {
                    self.emit_proposed_plan(&update);
                }
            }
            "imageGeneration" if self.interrupting.contains(turn_id) => {}
            "imageGeneration" => {
                self.complete_image_generation(turn_id, native_item_id, item);
            }
            "imageView" => {
                let (node, mut turn_item) = turn.dynamic_tool(&json!({
                    "type": "dynamicToolCall",
                    "id": native_item_id,
                    "tool": "view_image",
                    "arguments": { "path": item["path"] },
                    "status": "completed",
                }))?;
                turn_item["viewedImagePath"] = item["path"].clone();
                self.events.emit_item((node, turn_item));
            }
            _ => {}
        }
        None
    }

    fn complete_agent_message(&mut self, turn_id: &str, native_item_id: &str, item: &Value) {
        self.note_agent_message(turn_id, native_item_id, item);
        let known_texts = self
            .completed_final_answer_texts
            .get(turn_id)
            .cloned()
            .unwrap_or_default();
        let (update, text) = self.agent_message_deltas.complete(
            turn_id,
            native_item_id,
            text_of(item, "text"),
            true,
        );
        if let Some(update) = update {
            self.emit_agent_message(&update);
        }
        self.forget_final_answer_item(turn_id, native_item_id);
        let shown = known_texts.is_empty() || (!text.is_empty() && !known_texts.contains(&text));
        let context = self
            .turns
            .get_mut(turn_id)
            .map(|turn| Arc::clone(&turn.context));
        if let Some(context) = context.filter(|_| shown && is_final_answer(item)) {
            self.set_child_result(&context, &text);
        }
    }

    fn forget_final_answer_item(&mut self, turn_id: &str, native_item_id: &str) {
        if let Some(ids) = self.final_answer_item_ids.get_mut(turn_id) {
            ids.retain(|id| id != native_item_id);
            if ids.is_empty() {
                self.final_answer_item_ids.remove(turn_id);
            }
        }
    }

    /// A question that Codex does not wait for: the user's answer is their next message.
    fn ask_async_question(&mut self, turn_id: &str, native_item_id: &str, item: &Value) {
        let questions: Vec<Value> = item["questions"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, question)| {
                let options = question["options"].as_array().into_iter().flatten();
                json!({
                    "id": index.to_string(),
                    "header": "Question",
                    "question": question["title"],
                    "options": options
                        .map(|label| json!({ "label": label, "description": "" }))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        let asked = self.emit_user_input_request(
            turn_id,
            native_item_id,
            &format!("async:{native_item_id}"),
            &questions,
            true,
        );
        if let Err(error) = asked {
            tracing::warn!(%error, "Codex's question was not shown.");
            return;
        }
        self.forget_final_answer_item(turn_id, native_item_id);
    }

    fn complete_image_generation(&mut self, turn_id: &str, native_item_id: &str, item: &Value) {
        let settled = self.turns.settled.contains_key(turn_id);
        let Some(turn) = self.turns.get_mut(turn_id) else {
            return;
        };
        turn.emit_image_generation(&self.events, item, true);
        let saved_path = text_of(item, "savedPath").filter(|path| trim_text(Some(path)).is_some());
        if let Some(saved_path) = saved_path
            && item["status"] == "completed"
            && !present(&item["failure"])
        {
            turn.images
                .saved
                .push((native_item_id.to_owned(), saved_path.to_owned()));
        }
        if settled {
            turn.project_generated_images(&self.events);
        }
        turn.images.running.shift_remove(native_item_id);
        let pending = !turn.images.running.is_empty() || !turn.images.saved.is_empty();
        turn.emit_image_work_state(&self.events, pending);
        self.release_settled_turn_if_idle(turn_id);
    }

    /// Keeps the tool call of a capture running while `task` reads its app.
    pub fn set_mcp_app_capture(&mut self, turn_id: &str, item: Value, task: AbortHandle) {
        if let Some(turn) = self.turns.get_mut(turn_id) {
            let native_item_id = item_id(&item).to_owned();
            turn.mcp_app_captures
                .retain(|(id, _, _)| *id != native_item_id);
            turn.mcp_app_captures.push((native_item_id, item, task));
        }
    }

    /// Shows a captured tool call, with its app when `reference` is one; false when the call was
    /// settled meanwhile.
    pub fn mcp_app_captured(
        &mut self,
        turn_id: &str,
        item: &Value,
        reference: Option<&Value>,
    ) -> bool {
        let Some(turn) = self.turns.get_mut(turn_id) else {
            return false;
        };
        let Some(index) = turn
            .mcp_app_captures
            .iter()
            .position(|(id, _, _)| id == item_id(item))
        else {
            return false;
        };
        turn.mcp_app_captures.remove(index);
        if let Some((node, mut turn_item)) = turn.dynamic_tool(item) {
            if let Some(reference) = reference {
                let mut result = item["result"].clone();
                if item["status"] == "failed" {
                    result["isError"] = json!(true);
                }
                turn_item["output"] = json!({ MCP_APP_OUTPUT_KEY: reference, "result": result });
            }
            self.events.emit_item((node, turn_item));
        }
        self.release_settled_turn_if_idle(turn_id);
        true
    }

    /// `item/commandExecution/outputDelta`. Background commands write after their turn settled.
    pub fn command_output_delta(&mut self, payload: &Value) {
        let (Some(turn_id), Some(native_item_id), Some(delta)) = (
            text_of(payload, "turnId"),
            text_of(payload, "itemId"),
            text_of(payload, "delta"),
        ) else {
            return;
        };
        if let Some(turn) = self.turns.get_mut(turn_id) {
            self.events.emit(ProviderAdapterV2Event::CommandOutputDelta(
                CommandOutputDelta {
                    driver: CODEX_PROVIDER.to_owned(),
                    thread_id: turn.context.thread_id.clone(),
                    item_id: derive::turn_item_from_provider_item(CODEX_PROVIDER, native_item_id),
                    chunk: delta.to_owned(),
                },
            ));
        }
    }

    /// `item/plan/delta`.
    pub fn plan_delta(&mut self, now_ms: u64, payload: &Value) {
        if let (Some(turn_id), Some(native_item_id), Some(delta)) = (
            text_of(payload, "turnId"),
            text_of(payload, "itemId"),
            text_of(payload, "delta"),
        ) && self.is_active(turn_id)
        {
            self.recovered(turn_id);
            self.plan_deltas
                .append(now_ms, turn_id, native_item_id, delta);
        }
    }

    /// The `emit` of `planDeltas`.
    pub(super) fn emit_proposed_plan(&mut self, update: &ProviderTextDeltaUpdate) {
        let interrupted = self.terminalized_non_completed.contains(&update.turn_id);
        let completed = update.completed && !interrupted;
        if let Some(turn) = self.turns.get_mut(&update.turn_id) {
            turn.emit_plan(
                &self.events,
                &update.item_id,
                ("plan", "proposed_plan"),
                completed,
                fields(json!({ "markdown": update.text })),
                fields(json!({ "streaming": !completed })),
            );
        }
    }

    /// `turn/plan/updated`. Each update is a complete snapshot; nothing later completes the item.
    pub fn turn_plan_updated(&mut self, payload: &Value) {
        let Some(turn_id) = text_of(payload, "turnId") else {
            return;
        };
        self.recovered(turn_id);
        let Some(turn) = self.turns.active.get_mut(turn_id) else {
            return;
        };
        let steps: Option<Vec<Value>> = payload["plan"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, step)| {
                let number = index + 1;
                Some(json!({
                    "id": format!("step-{number}"),
                    "text": non_empty_text(text_of(step, "step"), &format!("Step {number}")),
                    "status": codex_plan_step_status(text_of(step, "status")?)?,
                }))
            })
            .collect();
        let Some(steps) = steps else {
            return;
        };
        let mut content = fields(json!({ "steps": steps }));
        if let Some(explanation) = trim_text(text_of(payload, "explanation")) {
            content.insert("explanation".to_owned(), json!(explanation));
        }
        turn.emit_plan(
            &self.events,
            &format!("turn-plan:{turn_id}"),
            ("todo_list", "todo_list"),
            true,
            content,
            Map::new(),
        );
    }

    /// `hook/completed`: warnings and feedback a hook showed, and why it stopped the turn.
    pub fn hook_completed(&mut self, payload: &Value) {
        let run = &payload["run"];
        let Some(turn) =
            text_of(payload, "turnId").and_then(|turn_id| self.turns.active.get_mut(turn_id))
        else {
            return;
        };
        if turn.context.native_thread_id() != text_of(payload, "threadId") {
            return;
        }
        let entries: &[Value] = run["entries"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let entry_text = |kind: &str| {
            entries
                .iter()
                .filter(|entry| entry["kind"] == kind)
                .filter_map(|entry| text_of(entry, "text"))
                .map(plain_hook_text)
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let event = text_of(run, "eventName").unwrap_or_default();
        let source = text_of(run, "source").map_or_else(String::new, |name| format!(" ({name})"));
        let hook_label = format!("{event} hook{source}");
        let notice = [entry_text("warning"), entry_text("feedback")]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if !notice.is_empty() {
            // `run.id` names the handler, not the run, so a hook firing twice needs its own item.
            let native_item_id = turn.context.fresh_item_id(&format!(
                "hook-warning:{}:{}",
                turn.context.provider_turn_id,
                text_of(run, "id").unwrap_or_default()
            ));
            let (_, started_at) = turn.context.position(&native_item_id, None);
            let (_, mut turn_item) = turn.context.item(
                &native_item_id,
                "system_notice",
                ("completed", "completed"),
                true,
                &started_at,
            );
            turn_item["nodeId"] = json!(turn.context.node_id);
            turn_item["nativeItemRef"]["strength"] = json!("weak");
            turn_item["type"] = json!("system_notice");
            turn_item["title"] = json!(hook_label);
            turn_item["message"] = json!(notice);
            self.events.emit(turn_item_updated(turn_item));
        }
        if run["status"] != "stopped" {
            return;
        }
        let reason = entry_text("stop");
        if reason.is_empty() {
            return;
        }
        turn.hook_stop_reason = Some(format!("{hook_label}: {reason}"));
    }

    /// Unloading an idle thread kills its terminals without completing their command items, while
    /// the shared session stays alive.
    pub(super) fn settle_closed_thread(&mut self, native_thread_id: &str) {
        let completed_at = now_iso();
        let mut settled = Vec::new();
        for (turn_id, turn) in &mut self.turns.settled {
            if turn.context.native_thread_id() == Some(native_thread_id) {
                turn.closed_command_ids
                    .extend(turn.running_commands.keys().cloned());
                turn.settle_commands(&self.events, "interrupted", &completed_at);
                settled.push(turn_id.clone());
            }
        }
        for turn_id in settled {
            self.release_settled_turn_if_idle(&turn_id);
        }
    }

    // MCP servers that failed to start.

    /// Codex names an expired sign-in, but a missing one only in text that says to run
    /// `codex mcp login` (`codexMcpStartupNeedsSignIn`).
    pub(super) fn note_mcp_startup_failure(
        &mut self,
        native_thread_id: &str,
        name: &str,
        payload: &Value,
    ) {
        if payload["status"] == "failed" {
            let error = text_of(payload, "error");
            let sign_in = payload["failureReason"] == "reauthenticationRequired"
                || error.is_some_and(|error| error.contains("mcp login"));
            let message =
                trim_text(error).unwrap_or_else(|| format!("MCP server {name} failed to start."));
            self.mcp_startup_failures
                .entry(native_thread_id.to_owned())
                .or_default()
                .insert(
                    name.to_owned(),
                    json!({ "message": message, "signIn": sign_in }),
                );
        } else if let Some(failures) = self.mcp_startup_failures.get_mut(native_thread_id) {
            failures.shift_remove(name);
            if failures.is_empty() {
                self.mcp_startup_failures.remove(native_thread_id);
            }
        }
    }

    /// `emitMcpStartupFailures`.
    pub(super) fn emit_mcp_startup_failures(&mut self, turn_id: &str) {
        let Some(turn) = self.turns.active.get_mut(turn_id) else {
            return;
        };
        let failures = turn
            .context
            .native_thread_id()
            .and_then(|native_thread_id| self.mcp_startup_failures.remove(native_thread_id));
        for (name, failure) in failures.into_iter().flatten() {
            let native_item_id = format!(
                "mcp-startup-failed:{}:{name}",
                turn.context.provider_turn_id
            );
            let (_, started_at) = turn.context.position(&native_item_id, None);
            let (_, mut turn_item) = turn.context.item(
                &native_item_id,
                "system_notice",
                ("completed", "completed"),
                true,
                &started_at,
            );
            turn_item["nodeId"] = json!(turn.context.node_id);
            turn_item["nativeItemRef"]["strength"] = json!("weak");
            turn_item["type"] = json!("system_notice");
            turn_item["title"] = json!(format!("MCP server {name} failed to start"));
            turn_item["message"] = failure["message"].clone();
            if failure["signIn"] == true {
                turn_item["mcpSignIn"] = json!({ "server": name });
            }
            self.events.emit(turn_item_updated(turn_item));
        }
    }
}
