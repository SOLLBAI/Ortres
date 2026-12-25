//! Port of `adapter.ts` lines 4196–4515 (part 10, #2635): thread registration, quiet checks,
//! reverts, snapshots, and what a turn needs before its prompt.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream;
use ortres_shared::js_text::js_trim;
use serde::Deserialize as _;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::claude_usage_limit::INSTRUCTIONS_KEY;
use super::state::next_page;
use super::wake::{text_of, weak_ref};
use super::{
    ModelRef, OPENCODE_PROVIDER, OpenCode2Failure, OpenCode2Session, Rule, ThreadMcp, ThreadState,
    TurnTerminal, now_iso, text_at, within,
};
use crate::adapter_event::ThreadDisposition;
use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_adapter_input::{ProviderAdapterV2TurnInput, ProviderAdapterV2TurnMessage};
use crate::provider_core::server_app_context::{AppContextEntry, trusted_app_context_instructions};
use crate::provider_core::server_id_allocator::derive;
use crate::provider_core::server_provider_adapter::ProviderAdapterV2ThreadSnapshot;
use crate::provider_core::server_runtime_instructions::build_runtime_instructions;
use crate::provider_opencode::server_adapter::abort_descendants::{OnDrop, spread};
use crate::provider_opencode::server_adapter::active_open_code_turn::protocol_error;
use crate::provider_opencode::server_adapter::task_session_id::t3_orchestration_system_prompt;
use crate::provider_opencode::server_mcp_server_name::t3_mcp_server_name;
use crate::provider_opencode::server_v2_open_code2_client::{
    MessageListInput, MessageOrder, OpenCodeClientError,
};
use crate::semver::compare_semver_versions;
use crate::server_attachment_prompt::{
    is_provider_native_image_attachment, provider_message_text_with_attachment_paths,
};

const REMOVE_MCP_TIMEOUT: Duration = Duration::from_secs(5);

const BACKGROUND_WAIT_INSTRUCTIONS: &str = "To wait for a background shell you started (tests, a build), call `t3_background_wait` with its shell ID before you end your turn. Do not mark work you leave running, or PRs.";

/// A `file:` URL of a path, as `NodeURL.pathToFileURL` writes it.
fn file_url(path: &str) -> Option<String> {
    let absolute = std::path::absolute(path).ok()?;
    let url = reqwest::Url::from_file_path(absolute).ok()?;
    Some(url.into())
}

impl OpenCode2Session {
    /// `writeTitle`.
    pub(super) async fn write_title(
        &self,
        state: &ThreadState,
        title: &str,
    ) -> Result<(), OpenCode2Failure> {
        let next = js_trim(title);
        // An empty title asks OpenCode to generate one.
        if next.is_empty() || state.fields().title.as_deref() == Some(next) {
            return Ok(());
        }
        let input = json!({ "sessionID": state.session_id, "title": next });
        self.client().session_update(&input).await?;
        state.fields().title = Some(next.to_owned());
        Ok(())
    }

    /// `register`, of a native `Session.Info`.
    pub(super) fn register(
        &self,
        provider_thread: Value,
        native: &Value,
        directory: &str,
    ) -> Arc<ThreadState> {
        let model = ModelRef::deserialize(&native["model"]).ok();
        let provider_thread = self.with_reported_model(provider_thread, model.as_ref());
        let session_id = text_at(native, "id");
        let state = match self.thread(&session_id) {
            Some(existing) => {
                existing.fields().provider_thread = provider_thread;
                existing
            }
            None => {
                let state = self.new_thread_state(&session_id, provider_thread, directory, None);
                let known = Arc::clone(&state);
                self.state().threads.insert(session_id, known);
                state
            }
        };
        {
            let mut fields = state.fields();
            fields.model = model;
            directory.clone_into(&mut fields.directory);
            if let Some(agent) = native["agent"].as_str() {
                agent.clone_into(&mut fields.agent);
            }
            fields.title = native["title"].as_str().map(str::to_owned);
            fields.rules = Vec::<Rule>::deserialize(&native["permissions"]).ok();
        }
        state
    }

    /// `ensureQuiet`: background reports can wake sessions into history being cut; rollback must
    /// wait for them too. `verb` is `"roll back"` or `"fork"`.
    pub(super) async fn ensure_quiet(
        self: &Arc<Self>,
        session_id: &str,
        verb: &str,
    ) -> Result<(), OpenCode2Failure> {
        let still_working = || {
            let detail =
                format!("Cannot {verb} OpenCode session {session_id} while it is still working");
            OpenCode2Failure::from(protocol_error(OPENCODE_PROVIDER, detail, None))
        };
        let state = self.thread(session_id);
        let active = state.as_ref().and_then(|state| state.active());
        // A stopped turn whose end was lost with the stream stays active here, so OpenCode's own
        // list decides whether it still runs.
        let stopped = active.clone().filter(|turn| turn.fields().interrupted);
        let starts = state.as_ref().map(|state| state.fields().starts);
        let busy_here = state.as_ref().is_some_and(|state| {
            let works = stopped.is_none() && (active.is_some() || self.is_busy(session_id));
            works || (verb == "roll back" && self.has_background(state))
        });
        if busy_here {
            return Err(still_working());
        }
        let unsure =
            stopped.is_some() || state.as_ref().is_none_or(|state| state.fields().unsettled);
        if unsure {
            let client = self.client();
            let active = within(self.timeouts.active_check, client.session_active()).await?;
            if active.iter().any(|id| id == session_id) {
                return Err(still_working());
            }
        }
        let (Some(state), Some(stopped)) = (state, stopped) else {
            return Ok(());
        };
        let _permit = self.lock.lock().await;
        // A run that started during the check may postdate OpenCode's answer.
        if Some(state.fields().starts) != starts {
            return Err(still_working());
        }
        if !state.is_active(&stopped) {
            return Ok(());
        }
        // Its end may still arrive late; unsettled swallows it and makes the next turn await its
        // start. OpenCode reported it idle, so any later start is a new run.
        {
            let mut fields = state.fields();
            fields.unsettled = true;
            fields.unsettled_started = true;
        }
        self.state().busy.remove(session_id);
        self.finish_turn(
            &state,
            &TurnTerminal::Interrupted,
            ThreadDisposition::Reusable,
        );
        Ok(())
    }

    /// `cancelStrandedSteers`.
    pub(super) async fn cancel_stranded_steers(&self, state: &ThreadState) {
        let stranded = state.fields().stranded_steers.clone();
        for inbox_id in stranded {
            let client = self.client();
            let cancel = client.session_inbox_cancel(&state.session_id, &inbox_id);
            match within(self.timeouts.request_reply, cancel).await {
                Ok(()) => {
                    let mut fields = state.fields();
                    fields.stranded_steers.retain(|steer| *steer != inbox_id);
                }
                Err(failure) => {
                    self.log_failure("Could not take back an OpenCode steer.", &failure);
                }
            }
        }
    }

    /// `clearRevert`: OpenCode 2.0.18 executes even unstaged revert clears; wait so that end cannot
    /// settle a T3 turn.
    pub(super) async fn clear_revert(&self, session_id: &str) -> Result<(), OpenCode2Failure> {
        let settled = watch::Sender::new(false);
        let mut ended = settled.subscribe();
        let clearing = settled.clone();
        self.state()
            .clearing
            .insert(session_id.to_owned(), clearing);
        let _forget = OnDrop::new(|| {
            self.state().clearing.remove(session_id);
        });
        let client = self.client();
        let clear = async {
            client.session_revert_clear(session_id).await?;
            // `settled` lives as long as this wait, so it cannot fail.
            let _ = ended.wait_for(|ended| *ended).await;
            Ok::<_, OpenCodeClientError>(())
        };
        within(self.timeouts.request_reply, clear).await?;
        self.state().staged_reverts.remove(session_id);
        Ok(())
    }

    /// `rollBackTo`. Leaves files to T3 checkpoints; history-only rewinds must preserve them.
    pub(super) async fn roll_back_to(
        &self,
        session_id: &str,
        boundary: &str,
    ) -> Result<(), OpenCode2Failure> {
        // Marked first: a rollback that fails or is dropped here leaves a stage which the next
        // turn must clear before its prompt commits it.
        self.state().staged_reverts.insert(session_id.to_owned());
        let client = self.client();
        // Bound each step so unresponsive servers cannot hold the gate and block the next turn.
        let limit = self.timeouts.request_reply;
        let rolled_back = async {
            within(
                limit,
                client.session_revert_stage(session_id, boundary, false),
            )
            .await?;
            within(limit, client.session_revert_commit(session_id)).await
        }
        .await;
        match &rolled_back {
            Ok(()) => {
                self.state().staged_reverts.remove(session_id);
            }
            Err(_) => {
                let cleared = self.clear_revert(session_id).await;
                self.log_ignored("Could not clear an OpenCode revert.", cleared);
            }
        }
        rolled_back
    }

    /// `userMessages`: the IDs of a session's prompts. Rollback must validate full history before
    /// native mutation, so it gives no types; forks only need prompts.
    pub(super) async fn user_messages(
        &self,
        session_id: &str,
        types: &[&str],
    ) -> Result<HashSet<String>, OpenCode2Failure> {
        let types: Vec<_> = if types.is_empty() {
            vec![None]
        } else {
            types.iter().map(|kind| Some((*kind).to_owned())).collect()
        };
        let mut prompts = HashSet::new();
        for message_type in types {
            let client = self.client();
            let mut next = Some(MessageListInput {
                session_id: session_id.to_owned(),
                limit: Some(100),
                message_type,
                ..MessageListInput::default()
            });
            while next.is_some() {
                let page = next_page(&client, &mut next).await?;
                let asked = page
                    .iter()
                    .filter(|message| message["type"] == "user" || message["type"] == "synthetic");
                prompts.extend(asked.map(|message| text_at(message, "id")));
            }
        }
        Ok(prompts)
    }

    /// `snapshotOf`.
    pub(super) async fn snapshot_of(
        &self,
        provider_thread: &Value,
        session_id: &str,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, OpenCode2Failure> {
        let client = self.client();
        let mut history = Vec::new();
        let mut next = Some(MessageListInput {
            session_id: session_id.to_owned(),
            order: Some(MessageOrder::Asc),
            limit: Some(100),
            ..MessageListInput::default()
        });
        while next.is_some() {
            history.extend(next_page(&client, &mut next).await?);
        }
        let thread_id = provider_thread["appThreadId"]
            .as_str()
            .unwrap_or(&self.input.thread_id);
        let messages = history
            .iter()
            .filter_map(|message| conversation_message(message, thread_id))
            .collect();
        let last_user = history
            .iter()
            .rfind(|message| message["type"] == "user")
            .map(|message| weak_ref(&text_at(message, "id")));
        let provider_thread = spread(
            provider_thread,
            json!({
                "providerSessionId": self.input.provider_session_id,
                "nativeConversationHeadRef": last_user,
                "status": "idle",
                "updatedAt": now_iso(),
            }),
        );
        Ok(ProviderAdapterV2ThreadSnapshot {
            provider_thread,
            messages,
            reasoning_message_ids: None,
            runtime_requests: Vec::new(),
            provider_payload: None,
        })
    }

    /// `promptText`.
    pub(super) fn prompt_text(&self, message: &ProviderAdapterV2TurnMessage) -> String {
        let host = &self.host;
        let resolve_attachment = |attachment: &Value| (host.resolve_attachment_path)(attachment);
        let extracted = host.resolve_extracted_text_path.as_ref();
        let resolve_extracted = extracted.map(|resolve| move |path: &str| resolve(path));
        let text = provider_message_text_with_attachment_paths(
            &message.text,
            &message.attachments,
            &resolve_attachment,
            resolve_extracted
                .as_ref()
                .map(|resolve| resolve as &dyn Fn(&str) -> Option<String>),
        );
        js_trim(&text).to_owned()
    }

    /// `promptFiles`.
    pub(super) async fn prompt_files(&self, attachments: &[Value]) -> Vec<Value> {
        // An external server may not share T3's attachment directory.
        if self.connection().external {
            return Vec::new();
        }
        let mut files = Vec::new();
        for attachment in attachments {
            if !is_provider_native_image_attachment(attachment) {
                continue;
            }
            let Some(path) = (self.host.resolve_attachment_path)(attachment) else {
                continue;
            };
            // OpenCode rejects the whole prompt if an attached file is missing.
            if (self.stat)(path.clone().into()).await.is_err() {
                continue;
            }
            if let Some(uri) = file_url(&path) {
                files.push(json!({ "uri": uri, "name": text_at(attachment, "name") }));
            }
        }
        files
    }

    /// `removeMcp`.
    pub(super) async fn remove_mcp(&self, mcp: &ThreadMcp) {
        let client = self.client();
        let remove = client.mcp_remove(&mcp.name, &mcp.directory);
        let removed = within(REMOVE_MCP_TIMEOUT, remove).await;
        self.log_ignored(
            "Could not remove Ortres's MCP server from OpenCode.",
            removed,
        );
    }

    /// Takes T3's MCP servers from OpenCode when the session closes.
    pub(super) async fn remove_all_mcp(self: &Arc<Self>) {
        let threads = self.threads();
        let mut removals = Vec::new();
        for mcp in threads.iter().filter_map(|state| state.fields().mcp.take()) {
            let session = Arc::clone(self);
            removals.push(async move { session.remove_mcp(&mcp).await });
        }
        stream::iter(removals)
            .buffer_unordered(8)
            .for_each(std::future::ready)
            .await;
    }

    /// `prepareTurn`: T3's MCP server and instructions.
    pub(super) async fn prepare_turn(
        &self,
        state: &ThreadState,
        input: &ProviderAdapterV2TurnInput,
    ) -> Result<(), OpenCode2Failure> {
        let mcp_session = self.mcp_sessions.read(&input.thread_id);
        let connection = self.connection();
        // An external server may not reach T3's MCP endpoint, as with 1.x.
        let reachable = mcp_session.as_ref().filter(|_| !connection.external);
        let wanted = reachable.map(|session| {
            let mcp = ThreadMcp {
                name: t3_mcp_server_name(&input.thread_id),
                directory: self.directory_of(input.runtime_policy.cwd.as_deref()),
                credential: session.authorization_header.clone(),
            };
            (mcp, session.endpoint.as_str())
        });
        let stale = {
            let mut fields = state.fields();
            let current = fields.mcp.as_ref();
            let changed = current.is_some_and(|current| {
                wanted.as_ref().is_none_or(|(wanted, _)| {
                    current.directory != wanted.directory || current.credential != wanted.credential
                })
            });
            if changed { fields.mcp.take() } else { None }
        };
        if let Some(stale) = stale {
            self.remove_mcp(&stale).await;
        }
        // Idle Location eviction drops runtime MCP servers without clearing T3's cache.
        // Re-adding an unchanged config keeps its existing connection.
        let mut mcp_available = false;
        if let Some((wanted, endpoint)) = wanted {
            let fresh = state.fields().mcp.is_none();
            let config = json!({
                "type": "remote",
                "url": endpoint,
                "headers": { "Authorization": wanted.credential },
                "oauth": false,
            });
            let client = self.client();
            let add = client.mcp_add(&wanted.name, &wanted.directory, config);
            match within(self.timeouts.inventory, add).await {
                Ok(()) => {
                    state.fields().mcp = Some(wanted);
                    mcp_available = true;
                }
                Err(failure) => {
                    self.log_failure("Could not add Ortres's MCP server to OpenCode.", &failure);
                }
            }
            // Before 2.2.6, OpenCode loads a new server's tools 100 ms after it connects, and a
            // prompt sent sooner lacks them.
            let settles = compare_semver_versions(&connection.version, "2.2.6").is_lt();
            if mcp_available && fresh && settles {
                tokio::time::sleep(self.timeouts.mcp_tool_reload_settle).await;
            }
        }
        let has_device_tools = mcp_session
            .as_ref()
            .and_then(|session| session.capabilities.as_ref())
            .is_some_and(|capabilities| capabilities.contains("device"));
        let instructions = turn_instructions(input, mcp_available, has_device_tools);
        if state.fields().instructions.as_ref() != Some(&instructions) {
            let client = self.client();
            client
                .session_put_instructions(&state.session_id, INSTRUCTIONS_KEY, &instructions)
                .await?;
            state.fields().instructions = Some(instructions);
        }
        Ok(())
    }
}

/// The user or assistant message a snapshot shows, if it has text.
fn conversation_message(message: &Value, thread_id: &str) -> Option<Value> {
    let (role, created_by, text) = match message["type"].as_str()? {
        "user" => ("user", "user", text_at(message, "text")),
        "assistant" => ("assistant", "agent", text_of(&message["content"])),
        _ => return None,
    };
    if text.is_empty() {
        return None;
    }
    let created = message["time"]["created"].as_f64().unwrap_or_default();
    let created_at = iso_from_epoch_ms(created as i64);
    let id = derive::message_from_provider_item(OPENCODE_PROVIDER, &text_at(message, "id"));
    Some(json!({
        "createdBy": created_by,
        "creationSource": "provider",
        "id": id,
        "threadId": thread_id,
        "runId": null,
        "nodeId": null,
        "role": role,
        "text": text,
        "attachments": [],
        "streaming": false,
        "createdAt": created_at,
        "updatedAt": created_at,
    }))
}

fn turn_instructions(
    input: &ProviderAdapterV2TurnInput,
    mcp_available: bool,
    has_device_tools: bool,
) -> String {
    let policy = serde_json::to_value(&input.runtime_policy).ok();
    let model = Some(input.model_selection.model.as_str());
    let app_context: Option<Vec<_>> = input.app_context.as_ref().map(|entries| {
        let entries = entries.iter().map(|entry| AppContextEntry {
            key: entry.key.clone(),
            text: entry.text.clone(),
            trusted: entry.trusted,
        });
        entries.collect()
    });
    let mut parts = vec![
        build_runtime_instructions("OpenCode", model, None, None, None, policy.as_ref()),
        t3_orchestration_system_prompt(mcp_available, has_device_tools),
    ];
    if mcp_available {
        parts.push(BACKGROUND_WAIT_INSTRUCTIONS.to_owned());
    }
    parts.push(trusted_app_context_instructions(app_context.as_deref()));
    parts.retain(|part| !part.is_empty());
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn a_snapshot_shows_only_messages_with_text() {
        let assistant = json!({
            "type": "assistant",
            "id": "msg_2",
            "time": { "created": 1000 },
            "content": [{ "type": "text", "text": "Done." }],
        });
        let shown = conversation_message(&assistant, "thread:1").unwrap_or_default();
        assert_eq!(shown["role"], "assistant");
        assert_eq!(shown["createdBy"], "agent");
        assert_eq!(shown["text"], "Done.");
        assert_eq!(shown["createdAt"], "1970-01-01T00:00:01.000Z");
        let empty = json!({ "type": "user", "id": "msg_1", "text": "" });
        assert_eq!(conversation_message(&empty, "thread:1"), None);
        let idle = json!({ "type": "idle", "id": "msg_3", "outcome": "succeeded" });
        assert_eq!(conversation_message(&idle, "thread:1"), None);
    }
}
