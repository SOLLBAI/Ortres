//! Reading, rolling back and forking native threads.

use ortres_provider::codex_thread_revert::{revert_codex_thread, revert_codex_thread_after_turn};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2ReadThreadSnapshotInput,
    ProviderAdapterV2RollbackTarget, ProviderAdapterV2RollbackThreadInput,
    ProviderAdapterV2ThreadSnapshot,
};
use serde_json::{Map, Value, json};

use super::super::params::{is_archived_message, native_ref, provider_thread_from_codex_thread};
use super::super::{CODEX_PROVIDER, CodexFailure, codex_timestamp};
use super::{CodexSession, provider_thread_id, request_error, require_native_thread_id};

/// Where a fork ends: after `last_turn_id`, or after dropping `rollback_turns` turns of a copy.
#[derive(Debug, PartialEq, Eq)]
pub(in super::super) struct ForkBoundary {
    pub last_turn_id: Option<String>,
    pub rollback_turns: usize,
}

fn rollback_error(provider_thread_id: String, cause: Box<Value>) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::RollbackThread {
        driver: CODEX_PROVIDER.to_owned(),
        provider_thread_id,
        checkpoint_id: None,
        cause: Some(cause),
    }
}

fn fork_error(source_thread_id: &str, cause: Box<Value>) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::ForkThread {
        driver: CODEX_PROVIDER.to_owned(),
        provider_thread_id: source_thread_id.to_owned(),
        cause: Some(cause),
    }
}

/// `isTerminalProviderTurn`. A `/goal` control turn never reaches Codex, so it does not count.
fn is_terminal_turn(turn: &Value) -> bool {
    !turn["nativeTurnRef"].is_null()
        && matches!(
            turn["status"].as_str(),
            Some("completed" | "interrupted" | "failed" | "cancelled")
        )
}

/// `countTerminalTurnsAfterBoundary`.
fn terminal_turns_after(turns: &[&Value], provider_turn_id: &Value) -> Option<usize> {
    let boundary = turns.iter().find(|turn| turn["id"] == *provider_turn_id)?;
    let boundary = boundary["ordinal"].as_i64();
    let later = turns
        .iter()
        .filter(|turn| turn["ordinal"].as_i64() > boundary && is_terminal_turn(turn));
    Some(later.count())
}

/// `resolveCodexRollbackTurnCount`.
pub(in super::super) fn rollback_turn_count(
    input: &ProviderAdapterV2RollbackThreadInput,
) -> Result<usize, ProviderAdapterV2Error> {
    let turns: Vec<&Value> = input.provider_thread_turns.iter().collect();
    let ProviderAdapterV2RollbackTarget::ProviderTurn { provider_turn, .. } = &input.target else {
        return Ok(turns.iter().filter(|turn| is_terminal_turn(turn)).count());
    };
    let thread_id = provider_thread_id(&input.provider_thread);
    let turn_id = provider_turn["id"].as_str().unwrap_or_default();
    let refuse = |why: String| {
        let cause = format!(
            "Cannot roll back Codex thread {thread_id} to provider turn {turn_id}: target turn {why}."
        );
        rollback_error(thread_id.clone(), Box::new(json!(cause)))
    };
    if provider_turn["providerThreadId"] != thread_id.as_str() {
        let other = provider_turn["providerThreadId"]
            .as_str()
            .unwrap_or_default();
        return Err(refuse(format!("belongs to provider thread {other}")));
    }
    terminal_turns_after(&turns, &provider_turn["id"])
        .ok_or_else(|| refuse("was not found in durable provider turn history".to_owned()))
}

/// `resolveCodexForkBoundary`. Codex includes its `lastTurnId`, and leaves the later turns out in
/// one step even when it keeps the history in pages.
pub(in super::super) fn fork_boundary(
    input: &ProviderAdapterV2ForkThreadInput,
) -> Result<ForkBoundary, ProviderAdapterV2Error> {
    let (Some(turn_id), Some(turns)) = (&input.provider_turn_id, &input.source_provider_turns)
    else {
        return Ok(ForkBoundary {
            last_turn_id: None,
            rollback_turns: 0,
        });
    };
    let source = &input.source_provider_thread;
    let turns: Vec<&Value> = turns
        .iter()
        .filter(|turn| turn["providerThreadId"] == source["id"])
        .collect();
    let rollback_turns = terminal_turns_after(&turns, &json!(turn_id)).ok_or_else(|| {
        let source_id = provider_thread_id(source);
        let cause = format!(
            "Cannot fork Codex thread from provider turn {turn_id}: source turn was not found in provider thread {source_id}."
        );
        fork_error(&source_id, Box::new(json!(cause)))
    })?;
    let last_turn_id = turns
        .iter()
        .find(|turn| turn["id"] == turn_id.as_str())
        .and_then(|turn| turn["nativeTurnRef"]["nativeId"].as_str())
        .map(str::to_owned);
    Ok(ForkBoundary {
        rollback_turns: if last_turn_id.is_some() {
            0
        } else {
            rollback_turns
        },
        last_turn_id,
    })
}

impl CodexSession {
    /// Resumes a native thread that this app-server unloaded. The model and the cwd are left out:
    /// they belong to whichever thread opened this shared app-server, and Codex resumes with the
    /// thread's own.
    pub(super) async fn load_thread(&self, provider_thread: &Value) -> Result<(), CodexFailure> {
        let native_thread_id = require_native_thread_id(provider_thread)?;
        let mut params = Map::new();
        params.insert("threadId".to_owned(), json!(native_thread_id));
        params.insert("excludeTurns".to_owned(), json!(true));
        params.extend(
            self.thread_runtime_params(provider_thread["appThreadId"].as_str(), None, None)
                .await?,
        );
        self.resume_native_thread(native_thread_id, &Value::Object(params))
            .await?;
        Ok(())
    }

    /// `readCodexThreadHistoryMetadata`: whether the thread's history is paginated, which is what
    /// Codex can revert, and whether this app-server has the thread loaded.
    async fn read_history_metadata(
        &self,
        native_thread_id: &str,
    ) -> Result<(bool, bool), CodexFailure> {
        let method = "thread/read";
        let params = json!({ "threadId": native_thread_id, "includeTurns": false });
        let answer = self.request(method, &params).await?;
        let thread = answer["thread"]
            .as_object()
            .ok_or(CodexFailure::InvalidResponse(method))?;
        let paginated = match thread.get("historyMode").map(Value::as_str) {
            Some(Some("paginated")) => true,
            None | Some(Some("legacy")) => false,
            Some(_) => return Err(CodexFailure::InvalidResponse(method)),
        };
        let loaded = answer["thread"]["status"]["type"] != "notLoaded";
        Ok((paginated, loaded))
    }

    /// The thread that is left after dropping its last `turns` turns.
    async fn revert_thread(
        &self,
        native_thread_id: &str,
        turns: usize,
    ) -> Result<Value, CodexFailure> {
        let answer = revert_codex_thread(
            |method, params| async move { self.request(method, &params).await },
            native_thread_id,
            turns,
        )
        .await?;
        Ok(answer["thread"].clone())
    }

    /// The thread that is left after reverting every turn newer than `kept_turn_id`.
    async fn revert_thread_after_turn(
        &self,
        native_thread_id: &str,
        kept_turn_id: &str,
        expected_turns: usize,
    ) -> Result<Value, CodexFailure> {
        let answer = revert_codex_thread_after_turn(
            |method, params| async move { self.request(method, &params).await },
            native_thread_id,
            kept_turn_id,
            expected_turns,
        )
        .await?;
        Ok(answer["thread"].clone())
    }

    /// The snapshot of `provider_thread` after Codex answered with its native `thread`.
    fn snapshot(
        mut provider_thread: Value,
        thread: Value,
        method: &'static str,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, CodexFailure> {
        let (Some(native_thread_id), true) =
            (thread["id"].as_str(), thread["updatedAt"].is_number())
        else {
            return Err(CodexFailure::InvalidResponse(method));
        };
        provider_thread["nativeThreadRef"] = native_ref(native_thread_id);
        provider_thread["updatedAt"] = json!(codex_timestamp(&thread["updatedAt"]));
        Ok(ProviderAdapterV2ThreadSnapshot {
            provider_thread,
            messages: Vec::new(),
            reasoning_message_ids: None,
            runtime_requests: Vec::new(),
            provider_payload: Some(thread),
        })
    }

    /// `readThreadSnapshot`.
    pub async fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error> {
        let read = async {
            let params = json!({
                "threadId": require_native_thread_id(&input.provider_thread)?,
                "includeTurns": true,
            });
            self.ensure_initialized().await?;
            let method = "thread/read";
            let mut answer = self.request(method, &params).await?;
            Self::snapshot(
                input.provider_thread.clone(),
                answer["thread"].take(),
                method,
            )
        };
        read.await.map_err(
            |failure: CodexFailure| ProviderAdapterV2Error::ReadThreadSnapshot {
                driver: CODEX_PROVIDER.to_owned(),
                provider_thread_id: provider_thread_id(&input.provider_thread),
                cause: Some(failure.into_cause()),
            },
        )
    }

    /// `rollbackThread`.
    pub async fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error> {
        self.rollback_thread_unmapped(&input)
            .await
            .map_err(|failure| {
                let provider_thread_id = provider_thread_id(&input.provider_thread);
                rollback_error(provider_thread_id, failure.into_cause())
            })
    }

    async fn rollback_thread_unmapped(
        &self,
        input: &ProviderAdapterV2RollbackThreadInput,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, CodexFailure> {
        let native_thread_id = require_native_thread_id(&input.provider_thread)?;
        let turns = rollback_turn_count(input)?;
        let mut provider_thread = input.provider_thread.clone();
        provider_thread["nativeConversationHeadRef"] = match &input.target {
            ProviderAdapterV2RollbackTarget::ProviderTurn { provider_turn, .. } => {
                provider_turn["nativeTurnRef"].clone()
            }
            ProviderAdapterV2RollbackTarget::ThreadStart { .. } => Value::Null,
        };
        let kept_native_turn_id = provider_thread["nativeConversationHeadRef"]["nativeId"]
            .as_str()
            .map(str::to_owned);
        provider_thread["status"] = json!("idle");
        if turns == 0 {
            return Ok(ProviderAdapterV2ThreadSnapshot {
                provider_thread,
                messages: Vec::new(),
                reasoning_message_ids: None,
                runtime_requests: Vec::new(),
                provider_payload: None,
            });
        }
        self.ensure_initialized().await?;
        let (paginated, loaded) = self.read_history_metadata(native_thread_id).await?;
        if !paginated {
            let cause = format!(
                "Cannot roll back Codex thread {native_thread_id}: the thread uses legacy history, which Codex 0.156 cannot revert."
            );
            let thread_id = provider_thread_id(&input.provider_thread);
            return Err(rollback_error(thread_id, Box::new(json!(cause))).into());
        }
        // Codex only reverts a thread it has loaded, which it has not after a restart.
        if !loaded {
            self.load_thread(&input.provider_thread).await?;
        }
        let thread = match kept_native_turn_id {
            Some(kept_turn_id) => {
                self.revert_thread_after_turn(native_thread_id, &kept_turn_id, turns)
                    .await?
            }
            None => self.revert_thread(native_thread_id, turns).await?,
        };
        self.state().forget_usage(native_thread_id);
        Self::snapshot(provider_thread, thread, "thread/revert")
    }

    /// `forkThread`.
    pub async fn fork_thread(
        &self,
        input: ProviderAdapterV2ForkThreadInput,
    ) -> Result<Value, ProviderAdapterV2Error> {
        self.fork_thread_unmapped(&input).await.map_err(|failure| {
            let source_id = provider_thread_id(&input.source_provider_thread);
            fork_error(&source_id, failure.into_cause())
        })
    }

    async fn fork_thread_unmapped(
        &self,
        input: &ProviderAdapterV2ForkThreadInput,
    ) -> Result<Value, CodexFailure> {
        let source = &input.source_provider_thread;
        let source_id = provider_thread_id(source);
        let native_thread_id = require_native_thread_id(source)?;
        let boundary = fork_boundary(input)?;
        // Node wraps the failures of the fork itself twice.
        let wrapped = |failure: CodexFailure| -> CodexFailure {
            fork_error(&source_id, failure.into_cause()).into()
        };
        let mut params = Map::new();
        params.insert("threadId".to_owned(), json!(native_thread_id));
        params.insert("excludeTurns".to_owned(), json!(true));
        if let Some(last_turn_id) = &boundary.last_turn_id {
            params.insert("lastTurnId".to_owned(), json!(last_turn_id));
        }
        params.extend(
            self.thread_runtime_params(
                Some(&input.target_thread_id),
                input.model_selection.as_ref(),
                input.runtime_policy.as_ref(),
            )
            .await?,
        );
        let params = Value::Object(params);
        let mut answer = self
            .fork_native_thread(native_thread_id, &params)
            .await
            .map_err(wrapped)?;
        let mut thread = answer["thread"].take();
        if boundary.rollback_turns > 0 {
            let fork_id = thread["id"]
                .as_str()
                .ok_or(CodexFailure::InvalidResponse("thread/fork"))?
                .to_owned();
            let (paginated, _) = self.read_history_metadata(&fork_id).await?;
            if !paginated {
                let cause = format!(
                    "Cannot fork Codex thread {native_thread_id} at provider turn {}: the source turn has no native Codex turn reference, and the forked thread uses legacy history which Codex 0.156 cannot revert.",
                    input.provider_turn_id.as_deref().unwrap_or_default()
                );
                return Err(fork_error(&source_id, Box::new(json!(cause))).into());
            }
            thread = self
                .revert_thread(&fork_id, boundary.rollback_turns)
                .await
                .map_err(wrapped)?;
        }
        let mut provider_thread = provider_thread_from_codex_thread(
            &input.target_thread_id,
            &self.provider_session_id,
            &self.options.instance_id,
            &thread,
        )
        .ok_or(CodexFailure::InvalidResponse("thread/fork"))?;
        provider_thread["ownerNodeId"] = json!(input.owner_node_id);
        let mut forked_from = json!({ "providerThreadId": source["id"] });
        if let Some(turn_id) = &input.provider_turn_id {
            forked_from["providerTurnId"] = json!(turn_id);
        }
        provider_thread["forkedFrom"] = forked_from;
        Ok(provider_thread)
    }

    /// `thread/fork`, which Codex refuses for an archived thread.
    async fn fork_native_thread(
        &self,
        native_thread_id: &str,
        params: &Value,
    ) -> Result<Value, CodexFailure> {
        self.ensure_initialized().await?;
        match self.request("thread/fork", params).await {
            Err(failure)
                if request_error(&failure)
                    .is_some_and(|error| is_archived_message(&error.error_message)) =>
            {
                self.request("thread/unarchive", &json!({ "threadId": native_thread_id }))
                    .await?;
                self.request("thread/fork", params).await
            }
            answered => answered,
        }
    }
}
