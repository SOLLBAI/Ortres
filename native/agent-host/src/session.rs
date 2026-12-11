//! One tokio task per session: history, compaction, per-session cwd, the
//! agent loop (LLM stream â†’ tool calls â†’ LLM ...), and persistence.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, McpServer, SessionNotification, SessionUpdate, StopReason,
    ToolCall, ToolCallContent, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::coalesce::Coalescer;
use crate::config::{Config, LlmConfig};
use crate::governor::Governor;
use crate::llm::{self, ChatRequest, Finish, Message, Role, StreamEvent, ToolCallReq, ToolSpec};
use crate::mcp::{McpServers, McpToolset};
use crate::store::Store;
use crate::tools::{self, ToolCtx};

/// Sends a `session/update` to the client.
pub type Notify = Arc<dyn Fn(SessionNotification) + Send + Sync>;
/// Completes a `session/prompt` request.
pub type Reply = Box<dyn FnOnce(Result<StopReason, String>) + Send>;

pub enum Cmd {
    Prompt {
        blocks: Vec<ContentBlock>,
        reply: Reply,
    },
}

pub struct Shared {
    pub cfg: Config,
    pub store: Store,
    pub governor: Governor,
    sessions: Mutex<HashMap<String, Handle>>,
    /// Built-in tool schemas, built once instead of once per prompt.
    builtin_specs: Arc<Vec<ToolSpec>>,
    /// Tool schemas and routes per MCP configuration, shared by all sessions.
    mcp_cache: Mutex<HashMap<String, Arc<McpToolset>>>,
    /// The complete tool list (built-ins + MCP) per MCP configuration.
    spec_cache: Mutex<HashMap<String, Arc<Vec<ToolSpec>>>>,
}

#[derive(Clone)]
struct Handle {
    tx: mpsc::UnboundedSender<Cmd>,
    cancel: Arc<Mutex<CancellationToken>>,
}

pub struct SessionInit {
    pub id: String,
    pub cwd: PathBuf,
    pub llm: LlmConfig,
    pub mcp_servers: Vec<McpServer>,
    pub history: Vec<Message>,
}

impl Shared {
    pub fn new(cfg: Config, store: Store) -> Arc<Shared> {
        let governor = Governor::new(
            cfg.shell_concurrency,
            cfg.shell_memory_limit,
            cfg.shell_timeout_secs,
        );
        Arc::new(Shared {
            cfg,
            store,
            governor,
            sessions: Mutex::new(HashMap::new()),
            builtin_specs: Arc::new(tools::builtin_specs()),
            mcp_cache: Mutex::new(HashMap::new()),
            spec_cache: Mutex::new(HashMap::new()),
        })
    }

    pub fn live_sessions(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    /// Start (or restart) the task for a session.
    pub fn spawn_session(self: &Arc<Self>, init: SessionInit, notify: Notify) {
        let (tx, rx) = mpsc::unbounded_channel();
        let cancel = Arc::new(Mutex::new(CancellationToken::new()));
        let handle = Handle {
            tx,
            cancel: cancel.clone(),
        };
        if let Some(old) = self
            .sessions
            .lock()
            .unwrap()
            .insert(init.id.clone(), handle)
        {
            old.cancel.lock().unwrap().cancel();
        }
        let persisted = init.history.len();
        let state = SessionState {
            id: init.id,
            cwd: init.cwd,
            llm: init.llm,
            history: init.history,
            persisted,
            mcp_decl: init.mcp_servers,
            mcp: None,
            specs: None,
            released: false,
            replace_on_persist: false,
            notify,
            cancel,
        };
        tokio::spawn(run(self.clone(), state, rx));
    }

    pub fn prompt(&self, id: &str, blocks: Vec<ContentBlock>, reply: Reply) {
        let handle = self.sessions.lock().unwrap().get(id).cloned();
        match handle {
            Some(h) => {
                if let Err(mpsc::error::SendError(Cmd::Prompt { reply, .. })) =
                    h.tx.send(Cmd::Prompt { blocks, reply })
                {
                    reply(Err(format!("session {id} has stopped")));
                }
            }
            None => reply(Err(format!(
                "unknown session {id}; call session/new or session/load first"
            ))),
        }
    }

    pub fn cancel(&self, id: &str) {
        if let Some(h) = self.sessions.lock().unwrap().get(id) {
            h.cancel.lock().unwrap().cancel();
        }
    }

    /// Stop the session task and free its history and MCP clients.
    pub fn close(&self, id: &str) {
        if let Some(h) = self.sessions.lock().unwrap().remove(id) {
            h.cancel.lock().unwrap().cancel();
        }
    }
}

struct SessionState {
    id: String,
    cwd: PathBuf,
    llm: LlmConfig,
    history: Vec<Message>,
    /// Number of history entries already written to SQLite.
    persisted: usize,
    mcp_decl: Vec<McpServer>,
    mcp: Option<McpServers>,
    /// The complete tool list for this session, shared from the cache.
    specs: Option<Arc<Vec<ToolSpec>>>,
    /// History was persisted and released; load it again before the next prompt.
    released: bool,
    /// A reload failed, so the next persist replaces the stored rows.
    replace_on_persist: bool,
    notify: Notify,
    cancel: Arc<Mutex<CancellationToken>>,
}

async fn run(shared: Arc<Shared>, mut st: SessionState, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    while let Some(cmd) = rx.recv().await {
        match cmd {
            Cmd::Prompt { blocks, reply } => {
                // A fresh token per prompt; session/cancel cancels the current one.
                let token = {
                    let mut slot = st.cancel.lock().unwrap();
                    if slot.is_cancelled() {
                        *slot = CancellationToken::new();
                    }
                    slot.clone()
                };
                // Boxed so an idle session task only holds a small future.
                let result = Box::pin(handle_prompt(&shared, &mut st, blocks, &token)).await;
                reply(result);
                // Idle between prompts: release the MCP client and the transcript. Both are
                // rebuilt on the next prompt, so an idle session keeps neither.
                if let Some(m) = st.mcp.take() {
                    m.shutdown().await;
                }
                if !st.history.is_empty() {
                    st.history = Vec::new();
                    st.persisted = 0;
                    st.released = true;
                }
            }
        }
    }
    if let Some(m) = st.mcp.take() {
        m.shutdown().await;
    }
}

fn prompt_text(blocks: &[ContentBlock]) -> String {
    let mut out = String::new();
    for b in blocks {
        let piece = match b {
            ContentBlock::Text(t) => t.text.clone(),
            other => {
                let v = serde_json::to_value(other).unwrap_or_default();
                match v["type"].as_str() {
                    Some("resource_link") => {
                        format!("[file: {}]", v["uri"].as_str().unwrap_or_default())
                    }
                    Some("resource") => {
                        let r = &v["resource"];
                        match r["text"].as_str() {
                            Some(text) => format!(
                                "[file: {}]\n{}",
                                r["uri"].as_str().unwrap_or_default(),
                                text
                            ),
                            None => format!("[file: {}]", r["uri"].as_str().unwrap_or_default()),
                        }
                    }
                    _ => continue,
                }
            }
        };
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&piece);
    }
    out
}

impl SessionState {
    fn send(&self, update: SessionUpdate) {
        (self.notify)(SessionNotification::new(self.id.clone(), update));
    }

    fn send_thought(&self, text: String) {
        self.send(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
            ContentBlock::from(text),
        )));
    }

    async fn persist(&mut self, store: &Store) {
        if self.replace_on_persist {
            if let Err(e) = store
                .replace_all(self.id.clone(), self.history.clone())
                .await
            {
                eprintln!(
                    "m3-agent-host: replace failed for session {}: {e:#}",
                    self.id
                );
                return;
            }
            self.persisted = self.history.len();
            self.replace_on_persist = false;
        }
        if self.persisted < self.history.len() {
            let new = self.history[self.persisted..].to_vec();
            if let Err(e) = store.append(self.id.clone(), self.persisted, new).await {
                eprintln!(
                    "m3-agent-host: persist failed for session {}: {e:#}",
                    self.id
                );
                return;
            }
            self.persisted = self.history.len();
        }
    }

    fn estimated_tokens(&self) -> usize {
        self.history.iter().map(Message::estimated_tokens).sum()
    }
}

/// Summarize everything but the last `keep` messages once the estimate passes the threshold.
async fn maybe_compact(shared: &Shared, st: &mut SessionState) {
    let cfg = &shared.cfg;
    if st.estimated_tokens() <= cfg.compact_threshold_tokens
        || st.history.len() <= cfg.compact_keep_messages + 1
    {
        return;
    }
    // Cut on a user message so tool calls stay paired with their results.
    let mut cut = st.history.len().saturating_sub(cfg.compact_keep_messages);
    while cut < st.history.len() && st.history[cut].role != Role::User {
        cut += 1;
    }
    if cut == 0 || cut >= st.history.len() {
        return;
    }
    let mut transcript = String::new();
    for m in &st.history[..cut] {
        let who = match m.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        };
        let body: String = m.content.chars().take(4000).collect();
        transcript.push_str(&format!("[{who}] {body}\n"));
        for c in &m.tool_calls {
            let a: String = c.arguments.chars().take(500).collect();
            transcript.push_str(&format!("[assistant called {}] {a}\n", c.name));
        }
    }
    let budget = cfg.compact_threshold_tokens * 2; // bytes â‰ˆ tokens*4, keep half the window
    if transcript.len() > budget {
        let mut start = transcript.len() - budget;
        while !transcript.is_char_boundary(start) {
            start += 1;
        }
        transcript = transcript[start..].to_string();
    }
    let req_msgs = [Message::user(format!(
        "Summarize this conversation so far for your own future reference. Keep decisions, file paths, open tasks and facts learned. Be concise.\n\n{transcript}"
    ))];
    let summary = match llm::complete_text(
        &st.llm,
        ChatRequest {
            system: "You write compact, factual conversation summaries.",
            messages: &req_msgs,
            tools: &[],
        },
    )
    .await
    {
        Ok(s) if !s.trim().is_empty() => s,
        _ => "(earlier messages were dropped to stay within the context window)".to_string(),
    };
    let mut new_history = Vec::with_capacity(st.history.len() - cut + 2);
    new_history.push(Message::user(format!(
        "[Summary of the earlier conversation]\n{summary}"
    )));
    new_history.push(Message::assistant(
        "Understood. Continuing from the summary.",
        vec![],
    ));
    new_history.extend(st.history.drain(cut..));
    st.history = new_history;
    match shared
        .store
        .replace_all(st.id.clone(), st.history.clone())
        .await
    {
        Ok(()) => st.persisted = st.history.len(),
        Err(e) => {
            eprintln!(
                "m3-agent-host: compaction persist failed for {}: {e:#}",
                st.id
            );
            st.persisted = 0;
        }
    }
    st.send_thought(format!("(compacted {cut} earlier messages into a summary)"));
}

async fn handle_prompt(
    shared: &Arc<Shared>,
    st: &mut SessionState,
    blocks: Vec<ContentBlock>,
    cancel: &CancellationToken,
) -> Result<StopReason, String> {
    if st.released {
        match shared.store.load(st.id.clone()).await {
            Ok(Some(row)) => {
                st.history = row.messages;
                st.persisted = st.history.len();
            }
            Ok(None) => {
                st.persisted = 0;
                st.replace_on_persist = true;
            }
            Err(e) => {
                eprintln!(
                    "m3-agent-host: history reload failed for session {}: {e:#}",
                    st.id
                );
                st.persisted = 0;
                st.replace_on_persist = true;
            }
        }
        st.released = false;
    }
    let key = serde_json::to_string(&st.mcp_decl).unwrap_or_default();
    let text = prompt_text(&blocks);
    st.history.push(Message::user(text));
    st.persist(&shared.store).await;
    maybe_compact(shared, st).await;

    if st.mcp.is_none() {
        let cached = shared.mcp_cache.lock().unwrap().get(&key).cloned();
        let (m, fresh) = if st.mcp_decl.is_empty() {
            (McpServers::empty(), None)
        } else {
            McpServers::connect(&st.mcp_decl, cached).await
        };
        if let Some(fresh) = fresh {
            shared.mcp_cache.lock().unwrap().insert(key.clone(), fresh);
        }
        for e in &m.errors {
            st.send_thought(format!("MCP: {e}"));
        }
        st.mcp = Some(m);
    }
    let cached_specs = shared.spec_cache.lock().unwrap().get(&key).cloned();
    let specs = match cached_specs {
        Some(specs) => specs,
        None => {
            let mut all = shared.builtin_specs.as_ref().clone();
            if let Some(m) = &st.mcp {
                all.extend(m.specs.iter().cloned());
            }
            let all = Arc::new(all);
            shared
                .spec_cache
                .lock()
                .unwrap()
                .insert(key.clone(), all.clone());
            all
        }
    };
    st.specs = Some(specs.clone());
    let interval = Duration::from_millis(shared.cfg.coalesce_ms);

    for _turn in 0..shared.cfg.max_turns {
        if cancel.is_cancelled() {
            return Ok(StopReason::Cancelled);
        }
        let (tx, mut rx) = mpsc::unbounded_channel::<StreamEvent>();
        let mut text = String::new();
        let mut calls: Vec<ToolCallReq> = Vec::new();
        let mut coalescer = Coalescer::new(interval);
        let finish;
        {
            let req = ChatRequest {
                system: &shared.cfg.system_prompt,
                messages: &st.history,
                tools: specs.as_slice(),
            };
            let llm_cfg = st.llm.clone();
            let mut sink = move |ev: StreamEvent| {
                let _ = tx.send(ev);
            };
            let fut = async move { llm::stream_chat(&llm_cfg, req, &mut sink).await };
            tokio::pin!(fut);
            let mut done: Option<Result<Finish, llm::LlmError>> = None;
            loop {
                let deadline = coalescer.deadline();
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        break;
                    }
                    ev = rx.recv() => match ev {
                        Some(StreamEvent::Text(t)) => {
                            text.push_str(&t);
                            if let Some(out) = coalescer.push(&t) {
                                st_send_text(&st.notify, &st.id, out);
                            }
                        }
                        Some(StreamEvent::ToolCall(c)) => calls.push(c),
                        Some(StreamEvent::Usage { .. }) => {}
                        None => break, // sender dropped: stream future finished
                    },
                    _ = async { tokio::time::sleep_until(deadline.unwrap().into()).await }, if deadline.is_some() => {
                        if let Some(out) = coalescer.poll(std::time::Instant::now()) {
                            st_send_text(&st.notify, &st.id, out);
                        }
                    }
                    r = &mut fut, if done.is_none() => {
                        done = Some(r);
                    }
                }
            }
            if let Some(out) = coalescer.flush() {
                st_send_text(&st.notify, &st.id, out);
            }
            finish = if cancel.is_cancelled() {
                None
            } else {
                Some(match done {
                    Some(r) => r,
                    None => fut.await,
                })
            };
        }
        let finish = match finish {
            None => {
                if !text.is_empty() {
                    st.history.push(Message::assistant(text, vec![]));
                    st.persist(&shared.store).await;
                }
                return Ok(StopReason::Cancelled);
            }
            Some(r) => r.map_err(|e| e.0)?,
        };

        st.history.push(Message::assistant(text, calls.clone()));
        st.persist(&shared.store).await;

        if calls.is_empty() {
            return Ok(if finish == Finish::Length {
                StopReason::MaxTokens
            } else {
                StopReason::EndTurn
            });
        }

        for call in calls {
            let args: serde_json::Value =
                serde_json::from_str(&call.arguments).unwrap_or(serde_json::Value::Null);
            st.send(SessionUpdate::ToolCall(
                ToolCall::new(call.id.clone(), tools::title_of(&call.name, &args))
                    .name(call.name.clone())
                    .kind(tools::kind_of(&call.name))
                    .status(ToolCallStatus::InProgress)
                    .raw_input(args.clone()),
            ));
            let result = if tools::is_builtin(&call.name) {
                let ctx = ToolCtx {
                    cwd: &st.cwd,
                    governor: &shared.governor,
                    cancel,
                };
                tokio::select! {
                    r = tools::run_builtin(&call.name, &call.arguments, &ctx) => r,
                    _ = cancel.cancelled() => Err("cancelled".to_string()),
                }
            } else if let Some(m) = st.mcp.as_ref().filter(|m| m.handles(&call.name)) {
                tokio::select! {
                    r = m.call(&call.name, &call.arguments) => r.map(|s| tools::truncate(s, tools::MAX_RESULT)),
                    _ = cancel.cancelled() => Err("cancelled".to_string()),
                }
            } else {
                Err(format!("unknown tool {}", call.name))
            };
            let (status, body) = match result {
                Ok(s) => (ToolCallStatus::Completed, s),
                Err(e) => (ToolCallStatus::Failed, format!("Error: {e}")),
            };
            let preview = tools::truncate(body.clone(), 4000);
            st.send(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                call.id.clone(),
                ToolCallUpdateFields::new()
                    .status(status)
                    .content(vec![ToolCallContent::from(preview)]),
            )));
            st.history.push(Message::tool(call.id, body));
            st.persist(&shared.store).await;
            if cancel.is_cancelled() {
                return Ok(StopReason::Cancelled);
            }
        }
    }
    Ok(StopReason::MaxTurnRequests)
}

fn st_send_text(notify: &Notify, id: &str, text: String) {
    notify(SessionNotification::new(
        id.to_string(),
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(text))),
    ));
}

/// Stream stored history to the client on `session/load`.
pub fn replay(history: &[Message], id: &str, notify: &Notify) {
    for m in history {
        let update = match m.role {
            Role::User => SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from(
                m.content.clone(),
            ))),
            Role::Assistant => {
                if !m.content.is_empty() {
                    notify(SessionNotification::new(
                        id.to_string(),
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(
                            m.content.clone(),
                        ))),
                    ));
                }
                for c in &m.tool_calls {
                    let args: serde_json::Value =
                        serde_json::from_str(&c.arguments).unwrap_or_default();
                    notify(SessionNotification::new(
                        id.to_string(),
                        SessionUpdate::ToolCall(
                            ToolCall::new(c.id.clone(), tools::title_of(&c.name, &args))
                                .name(c.name.clone())
                                .kind(tools::kind_of(&c.name))
                                .status(ToolCallStatus::Completed)
                                .raw_input(args),
                        ),
                    ));
                }
                continue;
            }
            Role::Tool => continue,
        };
        notify(SessionNotification::new(id.to_string(), update));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[tokio::test]
    async fn close_removes_the_session_from_the_map() {
        let cfg = Config::load(None).unwrap();
        let llm = cfg.llm.clone();
        let shared = Shared::new(cfg, Store::open_in_memory().unwrap());
        let notify: Notify = Arc::new(|_| {});
        shared.spawn_session(
            SessionInit {
                id: "s1".into(),
                cwd: std::env::temp_dir(),
                llm,
                mcp_servers: vec![],
                history: vec![],
            },
            notify,
        );
        assert_eq!(shared.live_sessions(), 1);

        shared.close("s1");

        assert_eq!(shared.live_sessions(), 0);
        // Closing an unknown or already-closed session is a no-op.
        shared.close("s1");
        assert_eq!(shared.live_sessions(), 0);
    }
}
