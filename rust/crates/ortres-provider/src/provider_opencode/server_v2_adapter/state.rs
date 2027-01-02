//! Port of `adapter.ts` lines 3634–4092 (part 9, #2634): following the event stream, reconnecting
//! when it is lost, and learning what happened meanwhile.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::claude_usage_limit::{
    BorrowedConnection, LOST_BACKGROUND, RECONNECT_ATTEMPTS, borrow, is_permanent_recovery_error,
    prompt_of, root_of, supports_native_goals, while_alive,
};
use super::take_reports::settle_steer;
use super::turn_item::ShellOutput;
use super::wake::string_field;
use super::window::{
    Asked, ends_execution, failed, native_failure, session_of_event, starts_execution, success_of,
};
use super::{
    ActiveTurn, BlockKind, BlockRef, CallStatus, ImageJobStatus, OpenCode2Failure,
    OpenCode2Session, ThreadState, TurnTerminal, WorkStatus, epoch_ms, text_at, within,
};
use crate::adapter_event::{OrchestrationV2ProviderFailureClass, ThreadDisposition};
use crate::provider_opencode::server_adapter::abort_descendants::lock;
use crate::provider_opencode::server_v2_open_code2_client::{
    MessageListInput, MessageOrder, OpenCode2Events, OpenCode2StreamEvent, OpenCodeClient,
    OpenCodeClientError, SILENT_STREAM_TIMEOUT,
};
use crate::provider_opencode::server_v2_open_code2_server::OpenCode2Server;
use crate::semver::compare_semver_versions;

const SHELL_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// The server a session borrows its connections from.
pub struct ServerLink {
    pub server: Arc<OpenCode2Server>,
    /// `nativeGoalSupport` of the adapter, which outlives its sessions.
    pub native_goal_support: Arc<Mutex<Option<bool>>>,
    /// `currentScope`: what keeps the current connection's server running.
    pub borrowed: Mutex<Option<BorrowedConnection>>,
}

/// What a turn's history says of its end.
#[derive(Debug, Clone, PartialEq)]
enum Backfill {
    /// OpenCode no longer knows the session.
    Missing,
    /// The `outcome` of its `idle` message and its `error`, when failed.
    Ended {
        outcome: String,
        error: Option<Value>,
    },
}

/// One page of `OpenCode2Client.paginate`; `next` becomes the input of the page after it.
pub(super) async fn next_page(
    client: &OpenCodeClient,
    next: &mut Option<MessageListInput>,
) -> Result<Vec<Value>, OpenCodeClientError> {
    let Some(input) = next.take() else {
        return Ok(Vec::new());
    };
    let page = client.message_list(&input).await?;
    if !page.data.is_empty()
        && let Some(cursor) = page.cursor.next
    {
        *next = Some(MessageListInput {
            order: None,
            cursor: Some(cursor),
            ..input
        });
    }
    Ok(page.data)
}

/// The messages up to and with `start`, newest first.
async fn read_back_to(
    client: &OpenCodeClient,
    session_id: &str,
    start: Option<&str>,
) -> Result<Vec<Value>, OpenCodeClientError> {
    let mut next = Some(MessageListInput {
        session_id: session_id.to_owned(),
        order: Some(MessageOrder::Desc),
        limit: Some(50),
        ..MessageListInput::default()
    });
    let mut read = Vec::new();
    while next.is_some() {
        for message in next_page(client, &mut next).await? {
            let ends = start.is_some_and(|start| message["id"] == start);
            read.push(message);
            if ends {
                return Ok(read);
            }
        }
    }
    Ok(read)
}

fn changes_roster(event: &OpenCode2StreamEvent) -> bool {
    let changes_inbox = match event {
        OpenCode2StreamEvent::Protocol(event) => [
            "session.inbox.enqueued",
            "session.inbox.delivered",
            "session.inbox.cancelled",
        ]
        .iter()
        .any(|kind| event["type"] == *kind),
        _ => false,
    };
    changes_inbox || starts_execution(event) || ends_execution(event)
}

impl OpenCode2Session {
    /// `failAll`; the caller holds [`Self::lock`].
    async fn fail_all(self: &Arc<Self>, message: &str) {
        self.state().stream_failure = Some(message.to_owned());
        lock(&self.reconnected).send_replace(true);
        for state in self.threads() {
            let class = OrchestrationV2ProviderFailureClass::TransportError;
            self.finish_turn(&state, &failed(message, class), ThreadDisposition::Broken);
        }
        for state in self.threads() {
            for call in self.running_calls(&state) {
                self.settle_call(&call, CallStatus::Failed, None);
            }
            let running: Vec<String> = {
                let fields = state.fields();
                let jobs = fields.image_jobs.iter();
                jobs.filter(|(_, job)| job.status == ImageJobStatus::Running)
                    .map(|(id, _)| id.to_owned())
                    .collect()
            };
            for job_id in running {
                let metadata = json!({ "jobID": job_id, "state": "error" });
                self.image_report(&state, message, Some(&metadata)).await;
            }
            let wakes = {
                let mut fields = state.fields();
                fields.reports.clear();
                std::mem::take(&mut fields.wakes)
            };
            for wake in wakes {
                wake.fields().dropped = true;
            }
            self.sync_roster_ancestors(&state);
        }
        self.set_session_status("error", Some(message));
        self.events.end();
    }

    /// `backfill`: replays what OpenCode saved of the running turn.
    async fn backfill(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
    ) -> Result<Option<Backfill>, OpenCode2Failure> {
        let Some(turn) = state.active() else {
            return Ok(None);
        };
        let (before, start) = {
            let fields = turn.fields();
            let prompt = prompt_of(&fields.provider_turn).map(str::to_owned);
            let start = match (&fields.before, prompt) {
                (Some(before), _) => before.clone(),
                (None, Some(prompt)) => Some(prompt),
                (None, None) => return Ok(None),
            };
            (fields.before.clone(), start)
        };
        let client = self.client();
        let read = read_back_to(&client, &state.session_id, start.as_deref()).await;
        let read = match read {
            Ok(read) => Some(read),
            Err(OpenCodeClientError::Declared {
                tag: "SessionNotFoundError",
                ..
            }) => None,
            Err(error) => return Err(error.into()),
        };
        let _permit = self.lock.lock().await;
        if !state.is_active(&turn) {
            return Ok(None);
        }
        let Some(mut recent) = read else {
            return Ok(Some(Backfill::Missing));
        };
        // Without this turn's start in history, all retrieved turns are older.
        if let Some(start) = &start
            && recent
                .last()
                .is_none_or(|last| last["id"] != start.as_str())
        {
            return Ok(None);
        }
        if matches!(before, Some(Some(_))) {
            recent.pop();
        }
        for message in recent.iter().filter(|it| it["type"] == "user") {
            settle_steer(&turn, &text_at(message, "id"));
        }
        let newest = recent.iter().find(|it| it["type"] == "assistant");
        if let Some(assistant) = newest {
            self.backfill_retry(state, &turn, assistant);
        }
        for message in recent.iter().rev() {
            if message["type"] == "assistant" && state.is_active(&turn) {
                self.backfill_message(state, &turn, message).await;
            }
        }
        let idle = recent.iter().find(|it| it["type"] == "idle");
        Ok(idle.map(|idle| Backfill::Ended {
            outcome: text_at(idle, "outcome"),
            error: idle.get("error").filter(|error| !error.is_null()).cloned(),
        }))
    }

    fn backfill_retry(&self, state: &ThreadState, turn: &ActiveTurn, assistant: &Value) {
        if let Some(retry) = assistant.get("retry") {
            // Snapshots omit when the retry was scheduled, so only its remaining delay is known.
            let at = retry["at"].as_f64().unwrap_or_default();
            self.update_retry(state, turn, retry, at - epoch_ms() as f64);
            return;
        }
        let answers = assistant["content"]
            .as_array()
            .is_some_and(|content| !content.is_empty());
        let retried = turn.fields().retry.is_some();
        if retried && assistant.get("error").is_none() && answers {
            self.emit_retry(state, turn, WorkStatus::Completed, None);
            turn.fields().retry = None;
        }
    }

    async fn backfill_message(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        message: &Value,
    ) {
        let content = message["content"].as_array().map_or(&[][..], Vec::as_slice);
        let streams = message["time"].get("streamed").is_none();
        let (mut texts, mut reasonings) = (0, 0);
        for (index, part) in content.iter().enumerate() {
            let (kind, next) = match part["type"].as_str() {
                Some("text") => (BlockKind::Text, &mut texts),
                Some("reasoning") => (BlockKind::Reasoning, &mut reasonings),
                Some("tool") => {
                    self.backfill_tool(state, turn, part).await;
                    continue;
                }
                _ => continue,
            };
            let block = BlockRef {
                assistant_message_id: text_at(message, "id"),
                ordinal: *next,
            };
            *next += 1;
            // OpenCode saves a block's text only when the block ends, so the last block of a
            // response still streaming stays open and keeps the text that already arrived.
            let open = streams && index + 1 == content.len();
            let saved = text_at(part, "text");
            let update = |text: String| {
                if open && !saved.starts_with(&text) {
                    text
                } else {
                    saved
                }
            };
            self.emit_text(state, turn, &block, kind, update, !open, None);
        }
    }

    async fn backfill_tool(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        part: &Value,
    ) {
        let id = text_at(part, "id");
        let name = text_at(part, "name");
        let native = &part["state"];
        self.on_tool_started(state, turn, &json!({ "id": id, "name": name }));
        if name == "question" {
            return;
        }
        let input = if native["input"].is_object() {
            native["input"].clone()
        } else {
            json!({})
        };
        self.on_tool_called(state, turn, &json!({ "id": id, "input": input }));
        match native["status"].as_str() {
            Some("completed") => {
                let mut data = json!({ "id": id, "content": native["content"].clone() });
                if let Some(metadata) = native.get("metadata") {
                    data["metadata"] = metadata.clone();
                }
                self.on_tool_success(state, turn, &data).await;
            }
            Some("error") => {
                let mut data = json!({ "id": id, "error": native["error"].clone() });
                if let Some(metadata) = native.get("metadata") {
                    data["metadata"] = metadata.clone();
                }
                self.on_tool_failed(state, turn, &data);
            }
            _ => {}
        }
    }

    /// `recoverImages`; the caller holds [`Self::lock`].
    async fn recover_images(&self, state: &Arc<ThreadState>) -> Result<(), OpenCode2Failure> {
        const SOURCE: &str = "experimental_image_generate";
        let draws = || {
            let fields = state.fields();
            let mut jobs = fields.image_jobs.values();
            jobs.any(|job| job.status == ImageJobStatus::Running)
        };
        if !draws() {
            return Ok(());
        }
        let client = self.client();
        let mut next = Some(MessageListInput {
            session_id: state.session_id.clone(),
            message_type: Some("synthetic".to_owned()),
            limit: Some(100),
            ..MessageListInput::default()
        });
        while next.is_some() {
            for message in next_page(&client, &mut next).await? {
                let metadata = message.get("metadata");
                if message["type"] == "synthetic"
                    && string_field(metadata, "source") == Some(SOURCE)
                {
                    let text = text_at(&message, "text");
                    self.image_report(state, &text, metadata).await;
                }
            }
        }
        let connection = self.connection();
        if !draws() || compare_semver_versions(&connection.version, "2.2.6").is_lt() {
            return Ok(());
        }
        for job in connection.api.image_jobs(&state.session_id).await? {
            if job.status == "running" {
                continue;
            }
            let text = format!(
                "Image generation {}. Output path: {} ({}).",
                job.status, job.path, job.model
            );
            let metadata = json!({ "source": SOURCE, "jobID": job.id, "state": job.status });
            self.image_report(state, &text, Some(&metadata)).await;
        }
        Ok(())
    }

    /// `reconcile`: ends, continues or asks again what changed while no event arrived. Restarts
    /// keep the previous `session.outcome`, so without an `idle` message the lost execution was
    /// interrupted.
    async fn reconcile(self: &Arc<Self>) -> Result<(), OpenCode2Failure> {
        let threads = self.threads();
        // Deepest sessions first: subagent turns end before their waiting parents.
        let mut running: Vec<_> = threads
            .iter()
            .filter(|state| state.active().is_some())
            .cloned()
            .collect();
        running.sort_by_cached_key(|state| Reverse(self.calls_above(&state.session_id).len()));
        let background: Vec<_> = threads
            .iter()
            .filter(|state| state.parent().is_none() && self.has_background(state))
            .cloned()
            .collect();
        let marked = threads.iter().any(|state| state.fields().unsettled);
        let nothing_known = {
            let state = self.state();
            state.busy.is_empty() && state.strays.is_empty()
        };
        if running.is_empty() && background.is_empty() && !marked && nothing_known {
            return Ok(());
        }
        let mut active = self.client().session_active().await?;
        self.forget_inactive(&active);
        for state in &running {
            self.reconcile_turn(state, &mut active).await?;
        }
        for state in self.threads() {
            let recovered = {
                let _permit = self.lock.lock().await;
                within(self.timeouts.inventory, self.recover_images(&state)).await
            };
            self.log_ignored("Could not recover OpenCode's image jobs.", recovered);
        }
        {
            let _permit = self.lock.lock().await;
            self.settle_lost_background(&background, &active);
        }
        self.reconcile_requests(&active).await
    }

    fn forget_inactive(&self, active: &[String]) {
        let gone: Vec<_> = {
            let mut state = self.state();
            state.busy.retain(|session_id| active.contains(session_id));
            let strays = state
                .strays
                .keys()
                .filter(|id| !active.iter().any(|known| known == *id));
            let strays: Vec<String> = strays.map(str::to_owned).collect();
            strays
                .iter()
                .map(|session_id| state.strays.remove(session_id))
                .collect()
        };
        drop(gone);
        for state in self.threads() {
            let mut fields = state.fields();
            if fields.unsettled && !active.contains(&state.session_id) {
                fields.unsettled_started = true;
            }
        }
    }

    async fn reconcile_turn(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        active: &mut Vec<String>,
    ) -> Result<(), OpenCode2Failure> {
        let Some(turn) = state.active() else {
            return Ok(());
        };
        turn.fields().missed_events = true;
        let ended = self.backfill(state).await?;
        if ended == Some(Backfill::Missing) {
            active.retain(|session_id| *session_id != state.session_id);
            self.state().busy.remove(&state.session_id);
        }
        let _permit = self.lock.lock().await;
        if !state.is_active(&turn) {
            return Ok(());
        }
        if active.contains(&state.session_id) {
            turn.fields().held_end = None;
            return Ok(());
        }
        let terminal = match ended {
            Some(Backfill::Missing) => {
                let interrupted = TurnTerminal::Interrupted;
                self.finish_turn(state, &interrupted, ThreadDisposition::Broken);
                return Ok(());
            }
            Some(Backfill::Ended { outcome, .. }) if outcome == "succeeded" => success_of(&turn),
            Some(Backfill::Ended { outcome, error }) if outcome == "failed" => match error {
                Some(error) => native_failure(&error),
                None => failed(
                    "OpenCode ended the turn with an error while Ortres was reconnecting.",
                    OrchestrationV2ProviderFailureClass::ProviderError,
                ),
            },
            _ => TurnTerminal::Interrupted,
        };
        self.end_execution(state, &turn, terminal);
        Ok(())
    }

    /// The caller holds [`Self::lock`].
    fn settle_lost_background(
        self: &Arc<Self>,
        background: &[Arc<ThreadState>],
        active: &[String],
    ) {
        for state in background {
            for call in self.running_calls(state) {
                let child = call.fields().child.clone();
                if child.is_none_or(|child| !active.contains(&child.session_id)) {
                    self.settle_call(&call, CallStatus::Interrupted, Some(LOST_BACKGROUND));
                }
            }
            let sessions = self.sessions_of(state);
            for session in &sessions {
                let wakes = std::mem::take(&mut session.fields().wakes);
                self.discard_wakes(session, &wakes);
                session.fields().reports.clear();
            }
            for session in sessions.iter().rev() {
                self.sync_roster(session);
            }
        }
        // Stopped off the lock held here; one still running waits for a Stop.
        let callers: Vec<_> = self.state().strays.values().cloned().collect();
        let mut roots: Vec<Arc<ThreadState>> = Vec::new();
        for root in callers.iter().map(root_of) {
            if !roots.iter().any(|known| Arc::ptr_eq(known, &root)) {
                roots.push(root);
            }
        }
        for root in roots {
            self.fork_stop_strays(&root);
        }
    }

    fn shown_requests(&self) -> HashSet<String> {
        let pending = self.pending();
        let ids = pending.iter().map(|entry| entry.native.id().to_owned());
        ids.collect()
    }

    async fn reconcile_requests(
        self: &Arc<Self>,
        active: &[String],
    ) -> Result<(), OpenCode2Failure> {
        let mut listed: HashMap<&str, HashSet<String>> = HashMap::new();
        for session_id in active {
            let Some(owner) = self.owner_of(session_id) else {
                continue;
            };
            let turn = self.request_turn(session_id).map(|target| target.turn);
            // Replies may settle during these reads; an older snapshot must not ask again.
            let known = self.shown_requests();
            let (permissions, forms) = self.list_requests(session_id).await?;
            let _permit = self.lock.lock().await;
            let owner_now = self.owner_of(session_id);
            let turn_now = self.request_turn(session_id).map(|target| target.turn);
            let same_owner = owner_now.is_some_and(|now| Arc::ptr_eq(&now, &owner));
            let same_turn = match (&turn_now, &turn) {
                (Some(now), Some(turn)) => Arc::ptr_eq(now, turn),
                (now, turn) => now.is_none() && turn.is_none(),
            };
            if !same_owner || !same_turn {
                continue;
            }
            let requests = permissions.iter().chain(&forms);
            let ids = requests.map(|request| text_at(request, "id")).collect();
            listed.insert(session_id, ids);
            let shown = self.shown_requests();
            let permissions = permissions.into_iter().map(Asked::Permission);
            for asked in permissions.chain(forms.into_iter().map(Asked::Form)) {
                let id = {
                    let (Asked::Permission(request) | Asked::Form(request)) = &asked;
                    text_at(request, "id")
                };
                if !shown.contains(&id) && !known.contains(&id) {
                    self.on_asked(asked).await;
                }
            }
        }
        let _permit = self.lock.lock().await;
        for entry in self.pending() {
            let open = listed.get(entry.session_id.as_str());
            if open.is_none_or(|open| !open.contains(entry.native.id())) {
                self.settle_request(&entry, "cancelled");
            }
        }
        Ok(())
    }

    /// One attempt of `reconnect`.
    async fn reconnect_once(
        self: &Arc<Self>,
        link: &ServerLink,
    ) -> Result<OpenCode2Events, OpenCode2Failure> {
        let next = borrow(Arc::clone(&link.server)).await?;
        let connection = next.connection.clone();
        let delay = self.timeouts.reconnect_delay;
        let api = &connection.api;
        let limit = self.timeouts.subscription;
        let subscribe = || async move {
            let accepted = api.events_within(limit, SILENT_STREAM_TIMEOUT).await;
            accepted.map_err(OpenCode2Failure::from)
        };
        let events = while_alive(&connection, delay, subscribe).await?;
        let native_goals = supports_native_goals(&connection);
        {
            let mut state = self.state();
            state.connection = connection.clone();
            state.session["capabilities"]["turns"]["supportsNativeGoals"] = json!(native_goals);
        }
        *lock(&link.native_goal_support) = Some(native_goals);
        let previous = lock(&link.borrowed).replace(next);
        drop(previous);
        // A restarted server forgot T3's MCP servers; the next turn adds them again. The gap may
        // have started a pending prompt unseen, so none may set a later wake's boundary.
        let threads = self.threads();
        for state in &threads {
            let mut fields = state.fields();
            fields.mcp = None;
            fields.goal_fresh = false;
            fields.goal_refreshing = false;
            fields.goal_revision += 1;
            for prompt in fields.external_prompts.values_mut() {
                prompt.leads = false;
            }
        }
        if native_goals {
            let reads: Vec<_> = threads.iter().map(|state| self.read_goal(state)).collect();
            let reads = stream::iter(reads).buffer_unordered(4).for_each(|read| {
                self.log_ignored("Could not read an OpenCode goal.", read);
                std::future::ready(())
            });
            let read = tokio::time::timeout(self.timeouts.inventory, reads).await;
            let read = read.map_err(OpenCode2Failure::from);
            self.log_ignored("Could not read OpenCode's goals.", read);
        }
        for state in self.threads() {
            let recovered = self.recover_shells(&state).await;
            self.log_ignored("Could not recover OpenCode's shells.", recovered);
        }
        // An owned process's exit, rather than a read deadline, bounds recovery; the bounded retry
        // then borrows a restarted server. HTTP waits stay outside the event lock so Stop can
        // still settle.
        if connection.process_exit.is_none() {
            within(self.timeouts.reconcile, self.reconcile()).await?;
        } else {
            while_alive(&connection, delay, || self.reconcile()).await?;
        }
        Ok(events)
    }

    /// `reconnect`. Borrows and process exits stay bounded; only a live owned process is waited on.
    async fn reconnect(
        self: &Arc<Self>,
        link: &ServerLink,
    ) -> Result<OpenCode2Events, OpenCode2Failure> {
        let owned = self.connection().process_exit.is_some();
        let mut attempt = 1;
        loop {
            match self.reconnect_once(link).await {
                Err(failure)
                    if attempt < RECONNECT_ATTEMPTS
                        && !(owned && is_permanent_recovery_error(&failure)) =>
                {
                    attempt += 1;
                    tokio::time::sleep(self.timeouts.reconnect_delay).await;
                }
                settled => return settled,
            }
        }
    }

    async fn follow_event(self: &Arc<Self>, event: OpenCode2StreamEvent) {
        let _permit = self.lock.lock().await;
        let session_id = session_of_event(&event).map(str::to_owned);
        let changes_roster = changes_roster(&event);
        self.handle_event(event).await;
        let state = session_id.and_then(|session_id| self.thread(&session_id));
        if let Some(state) = state.filter(|_| changes_roster) {
            self.sync_roster_ancestors(&state);
        }
    }

    /// `follow`: runs until the stream is lost for good.
    pub(super) async fn follow(self: Arc<Self>, link: Arc<ServerLink>, first: OpenCode2Events) {
        let mut events = first;
        loop {
            while let Some(Ok(event)) = events.next().await {
                self.follow_event(event).await;
            }
            // Terminal events are volatile: a reconnect loses some, and a restarted server cannot
            // end lost executions.
            let lost = "The OpenCode event stream was lost. Reconnecting.";
            self.state().stream_failure = Some(lost.to_owned());
            self.log_warning("Lost the OpenCode event stream; reconnecting.", json!({}));
            match self.reconnect(&link).await {
                Ok(next) => events = next,
                Err(failure) => {
                    let message =
                        "Could not reconnect to the OpenCode event stream; failing the session.";
                    self.log_failure(message, &failure);
                    let _permit = self.lock.lock().await;
                    self.fail_all("The OpenCode event stream was lost and could not reconnect.")
                        .await;
                    return;
                }
            }
            self.end_reconnect();
        }
    }

    /// The stream is back: lets go of the turns that wait for it.
    pub(super) fn end_reconnect(&self) {
        self.state().stream_failure = None;
        let fresh = watch::Sender::new(false);
        let waited = std::mem::replace(&mut *lock(&self.reconnected), fresh);
        waited.send_replace(true);
    }

    /// What tells of the end of the reconnect under way, if one is. The failure is read while the
    /// sender cannot be replaced, so a reconnect that ends right after this still tells.
    pub(super) fn reconnecting(&self) -> Option<watch::Receiver<bool>> {
        let reconnected = lock(&self.reconnected);
        let failed = self.state().stream_failure.is_some();
        failed.then(|| reconnected.subscribe())
    }

    /// Reads the output of running shells, for which OpenCode sends no events.
    pub(super) async fn poll_shells(self: Arc<Self>) {
        loop {
            self.read_running_shells().await;
            tokio::time::sleep(SHELL_POLL_INTERVAL).await;
        }
    }

    async fn read_running_shells(self: &Arc<Self>) {
        let shells = {
            let _permit = self.lock.lock().await;
            self.shells()
        };
        let mut reads: Vec<BoxFuture<'static, ()>> = Vec::new();
        for (id, shell) in shells {
            let (cursor, output) = {
                let fields = shell.fields();
                if !fields.running {
                    continue;
                }
                (fields.cursor, fields.output.clone())
            };
            let directory = shell.state.fields().directory.clone();
            let session = Arc::clone(self);
            reads.push(Box::pin(async move {
                let from = ShellOutput { cursor, output };
                let read = session.fetch_shell_output(&id, &directory, from, false);
                let next = match read.await {
                    Ok(next) => next,
                    Err(failure) => {
                        session.log_failure("Could not read an OpenCode shell.", &failure);
                        return;
                    }
                };
                let _permit = session.lock.lock().await;
                // An exit, Stop, or recovery may have consumed this cursor while the request was
                // in flight.
                let tracked = session.shell(&id);
                let same = tracked.is_some_and(|now| Arc::ptr_eq(&now, &shell));
                {
                    let mut fields = shell.fields();
                    let unread = fields.running && fields.cursor == cursor;
                    if !same || !unread || next.cursor <= cursor {
                        return;
                    }
                    let chunk = appended_output(cursor, next.cursor, &next.output);
                    fields.cursor = next.cursor;
                    fields.output = next.output;
                    drop(fields);
                    if !chunk.is_empty() {
                        session.emit_shell_delta(&id, &chunk);
                    }
                }
            }));
        }
        stream::iter(reads)
            .buffer_unordered(4)
            .for_each(std::future::ready)
            .await;
    }
}

fn appended_output(previous_cursor: u64, cursor: u64, output: &str) -> String {
    let added = usize::try_from(cursor.saturating_sub(previous_cursor)).unwrap_or(usize::MAX);
    let mut start = output.len().saturating_sub(added);
    while start < output.len() && !output.is_char_boundary(start) {
        start += 1;
    }
    output[start..].to_owned()
}

#[cfg(test)]
mod tests {
    use super::appended_output;

    #[test]
    fn polls_only_publish_the_bytes_they_added() {
        let mut output = String::new();
        let mut cursor = 0_u64;
        let mut persisted = 0_usize;
        for part in ["first\n", "second\n", "third\n"] {
            output.push_str(part);
            let next = cursor + part.len() as u64;
            let chunk = appended_output(cursor, next, &output);
            assert_eq!(chunk, part);
            persisted += chunk.len();
            cursor = next;
        }
        assert_eq!(persisted, output.len());
        assert_eq!(appended_output(0, 4, "a??b"), "a??b");
    }
}
