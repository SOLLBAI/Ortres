#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/orchestration-v2/ProviderSwitchService.ts`: what changing a thread's
//! model or provider does to its provider sessions.

use std::cmp::Reverse;
use std::sync::Arc;

use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_shared::date_parse::date_parse;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::model_switch::{ModelSelection, model_selections_equal};
use crate::provider_adapter_registry::{ProviderAdapterMetadata, ProviderAdapterRegistryV2};
use crate::provider_session_transition_policy::{
    DecideProviderSessionTransitionInput, ProviderContinuationIdentity,
    ProviderSelectionTransitionPlan, ProviderSessionTransition, ProviderSessionTransitionState,
    ProviderSessionTransitionTarget, decide_provider_session_transition,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSwitchPlanV2 {
    pub instance_changed: bool,
    pub release_provider_session_ids: Vec<String>,
    pub transition: ProviderSessionTransition,
}

/// What stopped a plan; the `cause` of `ProviderSwitchPlanError`.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderSwitchPlanCause {
    /// The transition was rejected, for this reason.
    Rejected(String),
    Adapter(ProviderAdapterV2Error),
    /// The projection or the adapter's plan does not have the shape its contract gives it.
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderSwitchPlanError {
    pub thread_id: String,
    pub target_provider_instance_id: String,
    pub cause: Box<ProviderSwitchPlanCause>,
}

impl ProviderSwitchPlanError {
    pub const TAG: &'static str = "ProviderSwitchPlanError";
}

impl std::fmt::Display for ProviderSwitchPlanError {
    // The TypeScript error declares no message.
    fn fmt(&self, _f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Ok(())
    }
}

impl std::error::Error for ProviderSwitchPlanError {}

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T, ProviderSwitchPlanCause> {
    T::deserialize(value).map_err(|error| ProviderSwitchPlanCause::Invalid(error.to_string()))
}

fn rows<'a>(projection: &'a Value, name: &str) -> &'a [Value] {
    projection[name].as_array().map_or(&[], Vec::as_slice)
}

fn is_live_provider_session(session: &Value) -> bool {
    !matches!(session["status"].as_str(), Some("stopped" | "error"))
}

/// `ProviderSwitchServiceV2`
#[derive(Clone)]
pub struct ProviderSwitchServiceV2 {
    adapters: Arc<dyn ProviderAdapterRegistryV2>,
}

impl ProviderSwitchServiceV2 {
    pub fn new(adapters: Arc<dyn ProviderAdapterRegistryV2>) -> Self {
        Self { adapters }
    }

    /// `projection` is a thread projection, of which `thread`, `providerSessions` and
    /// `providerThreads` are read; `target_model_selection` is a `ModelSelection`.
    pub async fn plan(
        &self,
        projection: &Value,
        target_model_selection: &Value,
    ) -> Result<ProviderSwitchPlanV2, ProviderSwitchPlanError> {
        self.plan_transition(projection, target_model_selection)
            .await
            .map_err(|cause| ProviderSwitchPlanError {
                thread_id: projection["thread"]["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                target_provider_instance_id: target_model_selection["instanceId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                cause: Box::new(cause),
            })
    }

    async fn metadata(&self, instance_id: &str) -> Option<ProviderAdapterMetadata> {
        if let Some(metadata) = self.adapters.get_metadata(instance_id) {
            return metadata.await.ok();
        }
        let adapter = self.adapters.get(instance_id).await.ok()?;
        let capabilities = adapter.get_capabilities().await.ok()?;
        let driver = adapter.driver().to_owned();
        Some(ProviderAdapterMetadata {
            continuation_key: format!("{driver}:instance:{instance_id}"),
            driver,
            enabled: true,
            capabilities,
        })
    }

    async fn plan_transition(
        &self,
        projection: &Value,
        target_model_selection: &Value,
    ) -> Result<ProviderSwitchPlanV2, ProviderSwitchPlanCause> {
        let thread = &projection["thread"];
        let current: ModelSelection = decode(&thread["modelSelection"])?;
        let target: ModelSelection = decode(target_model_selection)?;
        let instance_changed = current.instance_id != target.instance_id;
        let current_instance = self.metadata(&current.instance_id).await;
        let target_instance = self.metadata(&target.instance_id).await;
        let target_adapter = self.adapters.get(&target.instance_id).await.ok();

        let sessions = rows(projection, "providerSessions");
        let mut current_sessions: Vec<&Value> = sessions
            .iter()
            .filter(|session| session["providerInstanceId"] == *current.instance_id)
            .collect();
        current_sessions.sort_by_cached_key(|session| {
            Reverse(session["updatedAt"].as_str().and_then(date_parse))
        });
        let current_session = current_sessions
            .iter()
            .copied()
            .find(|session| is_live_provider_session(session));
        let negotiated_capabilities = current_session
            .or_else(|| current_sessions.first().copied())
            .map(|session| &session["capabilities"]);
        let active_thread_id = thread["activeProviderThreadId"].as_str();
        let has_native_thread = active_thread_id.is_some()
            && rows(projection, "providerThreads")
                .iter()
                .any(|provider_thread| {
                    provider_thread["id"].as_str() == active_thread_id
                        && provider_thread["providerInstanceId"] == *current.instance_id
                        && !provider_thread["nativeThreadRef"].is_null()
                });
        let has_conversation = current_session.is_some() || has_native_thread;

        let (Some(target_instance), Some(target_adapter)) = (target_instance, target_adapter)
        else {
            return Err(ProviderSwitchPlanCause::Rejected(
                "The target provider instance is unavailable.".to_owned(),
            ));
        };

        let selection_transition = if !instance_changed
            && !model_selections_equal(&current, &target)
            && current_instance.is_some()
            && has_conversation
        {
            Some(match negotiated_capabilities {
                // No session record left to switch in place; the next session starts with it.
                None => ProviderSelectionTransitionPlan::ApplyOnNextTurn,
                Some(capabilities) => {
                    let plan = target_adapter
                        .plan_selection_transition(json!({
                            "current": thread["modelSelection"],
                            "target": target_model_selection,
                            "sessionCapabilities": capabilities,
                        }))
                        .await
                        .map_err(ProviderSwitchPlanCause::Adapter)?;
                    decode(&plan)?
                }
            })
        } else {
            None
        };

        // A selection change keeps the thread where it is. A shared session's cwd is the
        // workspace of whichever thread opened it, not a move of this thread.
        let workspace = thread["worktreePath"]
            .as_str()
            .or_else(|| current_session.and_then(|session| session["cwd"].as_str()))
            .unwrap_or("<unresolved-workspace>")
            .to_owned();
        let state = |instance: ProviderAdapterMetadata, model_selection: ModelSelection| {
            Ok::<_, ProviderSwitchPlanCause>(ProviderSessionTransitionState {
                continuation_identity: ProviderContinuationIdentity {
                    driver_kind: instance.driver.clone(),
                    continuation_key: instance.continuation_key,
                },
                driver: instance.driver,
                model_selection,
                runtime_mode: decode(&thread["runtimeMode"])?,
                interaction_mode: decode(&thread["interactionMode"])?,
                workspace: workspace.clone(),
            })
        };
        let available = target_instance.enabled;
        let target_state = state(target_instance, target.clone())?;
        let current_state = current_instance
            .filter(|_| has_conversation)
            .map(|instance| state(instance, current))
            .transpose()?;
        let transition = decide_provider_session_transition(DecideProviderSessionTransitionInput {
            current: current_state,
            target: ProviderSessionTransitionTarget {
                driver: target_state.driver,
                continuation_identity: target_state.continuation_identity,
                model_selection: target_state.model_selection,
                runtime_mode: target_state.runtime_mode,
                interaction_mode: target_state.interaction_mode,
                workspace: target_state.workspace,
                available,
            },
            selection_transition,
        });
        if let ProviderSessionTransition::Reject { reason } = transition {
            return Err(ProviderSwitchPlanCause::Rejected(reason));
        }

        let is_released = |session: &&Value| {
            is_live_provider_session(session)
                && match transition {
                    // Release only the replaced session; peers can serve pooled or delegated
                    // bindings.
                    ProviderSessionTransition::RestartAndResume => {
                        current_session.is_some_and(|current| current["id"] == session["id"])
                    }
                    ProviderSessionTransition::CreateWithHandoff => {
                        session["providerInstanceId"] != *target.instance_id
                    }
                    _ => false,
                }
        };
        let release_provider_session_ids = sessions
            .iter()
            .filter(is_released)
            .filter_map(|session| session["id"].as_str().map(str::to_owned))
            .collect();
        Ok(ProviderSwitchPlanV2 {
            instance_changed,
            release_provider_session_ids,
            transition,
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use futures::future::{BoxFuture, FutureExt, ready};
    use ortres_provider::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
    use ortres_provider::provider_core::selection_transition::acp_selection_transition;
    use ortres_provider::provider_core::server_provider_adapter::{
        OrchestrationV2ProviderCapabilities, ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
        ProviderSelectionTransitionInput,
    };
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_adapter_registry::ProviderAdapterRegistryV2Error;

    const PRIMARY: &str = "codex_primary";
    const ACCOUNT: &str = "codex:account:primary";

    type Transition = Result<Value, ProviderAdapterV2Error>;
    type PlanTransition = fn(Value) -> Transition;

    #[derive(Clone)]
    struct TestAdapter {
        instance_id: String,
        plan: PlanTransition,
    }

    impl ProviderAdapterV2 for TestAdapter {
        fn instance_id(&self) -> &str {
            &self.instance_id
        }

        fn driver(&self) -> &str {
            "codex"
        }

        fn get_capabilities(
            &self,
        ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
        {
            ready(Ok(capabilities(false))).boxed()
        }

        fn plan_selection_transition(
            &self,
            input: ProviderSelectionTransitionInput,
        ) -> BoxFuture<'static, Transition> {
            ready((self.plan)(input)).boxed()
        }

        fn open_session(
            &self,
            _input: ProviderAdapterV2OpenSessionInput,
        ) -> BoxFuture<
            'static,
            Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>,
        > {
            panic!("ProviderSwitchService tests do not open sessions.")
        }
    }

    struct TestRegistry {
        continuation_keys: HashMap<&'static str, &'static str>,
        plan: PlanTransition,
        has_metadata: bool,
        enabled: bool,
    }

    impl ProviderAdapterRegistryV2 for TestRegistry {
        fn get(
            &self,
            instance_id: &str,
        ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2>, ProviderAdapterRegistryV2Error>>
        {
            let instance_id = instance_id.to_owned();
            let found = if self.continuation_keys.contains_key(instance_id.as_str()) {
                Ok(Arc::new(TestAdapter {
                    instance_id,
                    plan: self.plan,
                }) as Arc<dyn ProviderAdapterV2>)
            } else {
                Err(ProviderAdapterRegistryV2Error::Lookup { instance_id })
            };
            ready(found).boxed()
        }

        fn list(&self) -> BoxFuture<'static, Vec<String>> {
            let ids = self.continuation_keys.keys().map(|id| (*id).to_owned());
            ready(ids.collect()).boxed()
        }

        fn get_metadata(
            &self,
            instance_id: &str,
        ) -> Option<
            BoxFuture<'static, Result<ProviderAdapterMetadata, ProviderAdapterRegistryV2Error>>,
        > {
            if !self.has_metadata {
                return None;
            }
            let found = match self.continuation_keys.get(instance_id) {
                Some(key) => Ok(ProviderAdapterMetadata {
                    driver: "codex".to_owned(),
                    continuation_key: (*key).to_owned(),
                    enabled: self.enabled,
                    capabilities: capabilities(false),
                }),
                None => Err(ProviderAdapterRegistryV2Error::Lookup {
                    instance_id: instance_id.to_owned(),
                }),
            };
            Some(ready(found).boxed())
        }
    }

    fn restart_session(_input: Value) -> Transition {
        Ok(json!({ "type": "restart_session" }))
    }

    fn apply_on_next_turn(_input: Value) -> Transition {
        Ok(json!({ "type": "apply_on_next_turn" }))
    }

    fn acp(input: Value) -> Transition {
        let input = serde_json::from_value(input).unwrap();
        Ok(serde_json::to_value(acp_selection_transition(input)).unwrap())
    }

    fn registry(
        continuation_keys: &[(&'static str, &'static str)],
        plan: PlanTransition,
    ) -> TestRegistry {
        TestRegistry {
            continuation_keys: continuation_keys.iter().copied().collect(),
            plan,
            has_metadata: true,
            enabled: true,
        }
    }

    fn primary(plan: PlanTransition) -> TestRegistry {
        registry(&[(PRIMARY, ACCOUNT)], plan)
    }

    /// The member of the session's capabilities that the plans here read.
    fn capabilities(supports_model_switch_in_session: bool) -> Value {
        json!({ "sessions": { "supportsModelSwitchInSession": supports_model_switch_in_session } })
    }

    fn session(id: &str, status: &str, updated_at: &str) -> Value {
        json!({
            "id": id,
            "providerInstanceId": PRIMARY,
            "status": status,
            "cwd": "/repo",
            "capabilities": capabilities(false),
            "updatedAt": updated_at,
        })
    }

    const NOW: &str = "2026-06-20T00:00:00.000Z";
    const ONE_SECOND_LATER: &str = "2026-06-20T00:00:01.000Z";
    const TWO_SECONDS_LATER: &str = "2026-06-20T00:00:02.000Z";

    fn projection(provider_sessions: Value) -> Value {
        json!({
            "thread": {
                "id": "thread_switch_service",
                "modelSelection": { "instanceId": PRIMARY, "model": "gpt-5.1-codex" },
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "worktreePath": "/repo",
            },
            "providerSessions": provider_sessions,
            "providerThreads": [],
        })
    }

    fn live_projection() -> Value {
        projection(json!([session("session_primary", "ready", NOW)]))
    }

    fn dead_native_thread_projection(status: &str, session_capabilities: Value) -> Value {
        let mut dead = session("dead_session", status, ONE_SECOND_LATER);
        dead["capabilities"] = session_capabilities;
        let mut projection = projection(json!([dead]));
        projection["thread"]["activeProviderThreadId"] = json!("provider-thread:native");
        projection["providerThreads"] = json!([{
            "id": "provider-thread:native",
            "driver": "codex",
            "providerInstanceId": PRIMARY,
            "providerSessionId": "dead_session",
            "appThreadId": "thread_switch_service",
            "ownerNodeId": null,
            "nativeThreadRef": {
                "driver": "codex",
                "nativeId": "native-thread:abc",
                "strength": "strong",
            },
            "nativeConversationHeadRef": null,
            "status": "idle",
            "firstRunOrdinal": null,
            "lastRunOrdinal": null,
            "handoffIds": [],
            "forkedFrom": null,
            "createdAt": NOW,
            "updatedAt": NOW,
        }]);
        projection
    }

    async fn plan(
        registry: TestRegistry,
        projection: &Value,
        instance_id: &str,
        model: &str,
    ) -> Result<ProviderSwitchPlanV2, ProviderSwitchPlanError> {
        ProviderSwitchServiceV2::new(Arc::new(registry))
            .plan(
                projection,
                &json!({ "instanceId": instance_id, "model": model }),
            )
            .await
    }

    fn planned(
        instance_changed: bool,
        transition: ProviderSessionTransition,
        released: &[&str],
    ) -> ProviderSwitchPlanV2 {
        ProviderSwitchPlanV2 {
            instance_changed,
            release_provider_session_ids: released.iter().map(|id| (*id).to_owned()).collect(),
            transition,
        }
    }

    fn rejected(reason: &str, target_instance_id: &str) -> ProviderSwitchPlanError {
        ProviderSwitchPlanError {
            thread_id: "thread_switch_service".to_owned(),
            target_provider_instance_id: target_instance_id.to_owned(),
            cause: Box::new(ProviderSwitchPlanCause::Rejected(reason.to_owned())),
        }
    }

    // ProviderSwitchService.test.ts:110
    #[tokio::test]
    async fn releases_the_newest_live_session_not_the_newest_record_overall() {
        let projection = projection(json!([
            session("session_primary", "ready", NOW),
            session("session_newer_live", "ready", ONE_SECOND_LATER),
            session("dead_session", "stopped", TWO_SECONDS_LATER),
        ]));
        assert_eq!(
            plan(
                primary(restart_session),
                &projection,
                PRIMARY,
                "gpt-5.2-codex"
            )
            .await,
            Ok(planned(
                false,
                ProviderSessionTransition::RestartAndResume,
                &["session_newer_live"],
            ))
        );
    }

    // ProviderSwitchService.test.ts:140
    #[tokio::test]
    async fn creates_a_fresh_session_with_handoff_when_every_recorded_session_is_dead() {
        let projection = projection(json!([
            session("dead_session_older", "stopped", ONE_SECOND_LATER),
            session("dead_session_newer", "error", TWO_SECONDS_LATER),
        ]));
        assert_eq!(
            plan(
                primary(restart_session),
                &projection,
                PRIMARY,
                "gpt-5.2-codex"
            )
            .await,
            Ok(planned(
                false,
                ProviderSessionTransition::CreateWithHandoff,
                &[],
            ))
        );
    }

    // ProviderSwitchService.test.ts:201
    #[tokio::test]
    async fn falls_back_to_the_native_provider_thread_when_every_recorded_session_is_dead() {
        let projection = dead_native_thread_projection("stopped", capabilities(false));
        assert_eq!(
            plan(
                primary(restart_session),
                &projection,
                PRIMARY,
                "gpt-5.2-codex"
            )
            .await,
            Ok(planned(
                false,
                ProviderSessionTransition::RestartAndResume,
                &[],
            ))
        );
    }

    // ProviderSwitchService.test.ts:217
    #[tokio::test]
    async fn hands_off_from_a_native_provider_thread_after_its_session_detaches() {
        let mut projection = dead_native_thread_projection("stopped", capabilities(false));
        projection["providerSessions"] = json!([]);
        let adapters = registry(
            &[(PRIMARY, ACCOUNT), ("codex_other", "codex:account:other")],
            restart_session,
        );
        assert_eq!(
            plan(adapters, &projection, "codex_other", "gpt-5.2-codex").await,
            Ok(planned(
                true,
                ProviderSessionTransition::CreateWithHandoff,
                &[],
            ))
        );
    }

    // ProviderSwitchService.test.ts:239
    #[tokio::test]
    async fn applies_a_model_change_on_next_turn_when_a_dead_session_negotiated_model_switching() {
        for status in ["stopped", "error"] {
            let projection = dead_native_thread_projection(status, capabilities(true));
            assert_eq!(
                plan(primary(acp), &projection, PRIMARY, "gpt-5.2-codex").await,
                Ok(planned(
                    false,
                    ProviderSessionTransition::SwitchModelInSession,
                    &[],
                )),
                "{status}"
            );
        }
    }

    // ProviderSwitchService.test.ts:260
    #[tokio::test]
    async fn applies_a_model_change_on_next_turn_after_a_settled_threads_session_detached() {
        let mut projection = dead_native_thread_projection("stopped", capabilities(false));
        projection["providerSessions"] = json!([]);
        assert_eq!(
            plan(primary(acp), &projection, PRIMARY, "gpt-5.2-codex").await,
            Ok(planned(
                false,
                ProviderSessionTransition::SwitchModelInSession,
                &[],
            ))
        );
    }

    // ProviderSwitchService.test.ts:278
    #[tokio::test]
    async fn rejects_a_model_change_the_dead_record_never_negotiated_support_for() {
        let projection = dead_native_thread_projection("stopped", capabilities(false));
        assert_eq!(
            plan(primary(acp), &projection, PRIMARY, "gpt-5.2-codex").await,
            Err(rejected(
                "The active ACP session does not expose a model-switch capability.",
                PRIMARY,
            ))
        );
    }

    // ProviderSwitchService.test.ts:297
    #[tokio::test]
    async fn distinguishes_compatible_and_incompatible_instances_of_the_same_driver() {
        for (target, transition) in [
            (
                "codex_compatible",
                ProviderSessionTransition::RestartAndResume,
            ),
            (
                "codex_incompatible",
                ProviderSessionTransition::CreateWithHandoff,
            ),
        ] {
            let adapters = registry(
                &[
                    (PRIMARY, ACCOUNT),
                    ("codex_compatible", ACCOUNT),
                    ("codex_incompatible", "codex:account:other"),
                ],
                restart_session,
            );
            assert_eq!(
                plan(adapters, &live_projection(), target, "gpt-5.1-codex").await,
                Ok(planned(true, transition, &["session_primary"])),
                "{target}"
            );
        }
    }

    // ProviderSwitchService.test.ts:324
    #[tokio::test]
    async fn applies_a_next_turn_selection_change_when_a_shared_sessions_cwd_is_another_threads() {
        let mut projection = live_projection();
        projection["providerSessions"][0]["cwd"] = json!("/other-thread-worktree");
        let planned_change = ProviderSwitchServiceV2::new(Arc::new(primary(apply_on_next_turn)))
            .plan(
                &projection,
                &json!({
                    "instanceId": PRIMARY,
                    "model": "gpt-5.1-codex",
                    "options": [{ "id": "fastMode", "value": true }],
                }),
            )
            .await;
        assert_eq!(
            planned_change,
            Ok(planned(
                false,
                ProviderSessionTransition::SwitchModelInSession,
                &[],
            ))
        );
    }

    // The branches below have no TypeScript test.
    #[tokio::test]
    async fn rejects_an_unknown_or_disabled_target() {
        let reason = "The target provider instance is unavailable.";
        assert_eq!(
            plan(
                primary(restart_session),
                &live_projection(),
                "missing",
                "gpt-5.1-codex",
            )
            .await,
            Err(rejected(reason, "missing"))
        );
        let disabled = TestRegistry {
            enabled: false,
            ..primary(restart_session)
        };
        assert_eq!(
            plan(disabled, &live_projection(), PRIMARY, "gpt-5.1-codex").await,
            Err(rejected(reason, PRIMARY))
        );
    }

    #[tokio::test]
    async fn hands_off_when_the_current_instance_is_gone() {
        let adapters = registry(&[("codex_other", ACCOUNT)], restart_session);
        assert_eq!(
            plan(adapters, &live_projection(), "codex_other", "gpt-5.1-codex").await,
            Ok(planned(
                true,
                ProviderSessionTransition::CreateWithHandoff,
                &["session_primary"],
            ))
        );
    }

    #[tokio::test]
    async fn reuses_the_session_when_nothing_changes() {
        assert_eq!(
            plan(
                primary(restart_session),
                &live_projection(),
                PRIMARY,
                "gpt-5.1-codex",
            )
            .await,
            Ok(planned(false, ProviderSessionTransition::Reuse, &[]))
        );
    }

    #[tokio::test]
    async fn a_registry_without_metadata_continues_only_the_same_instance() {
        let adapters = |plan| TestRegistry {
            has_metadata: false,
            ..registry(&[(PRIMARY, ACCOUNT), ("codex_other", ACCOUNT)], plan)
        };
        for (target, model, transition, released) in [
            (
                PRIMARY,
                "gpt-5.2-codex",
                ProviderSessionTransition::SwitchModelInSession,
                &[][..],
            ),
            (
                "codex_other",
                "gpt-5.1-codex",
                ProviderSessionTransition::CreateWithHandoff,
                &["session_primary"][..],
            ),
        ] {
            assert_eq!(
                plan(
                    adapters(apply_on_next_turn),
                    &live_projection(),
                    target,
                    model
                )
                .await,
                Ok(planned(target != PRIMARY, transition, released)),
                "{target}"
            );
        }
    }

    #[tokio::test]
    async fn keeps_the_adapters_error_and_reports_an_unreadable_plan() {
        let failure = || ProviderAdapterV2Error::SessionStopped {
            driver: "codex".to_owned(),
        };
        let failed = plan(
            primary(|_| {
                Err(ProviderAdapterV2Error::SessionStopped {
                    driver: "codex".to_owned(),
                })
            }),
            &live_projection(),
            PRIMARY,
            "gpt-5.2-codex",
        )
        .await
        .unwrap_err();
        assert_eq!(*failed.cause, ProviderSwitchPlanCause::Adapter(failure()));
        let unreadable = plan(
            primary(|_| Ok(json!({ "type": "unknown" }))),
            &live_projection(),
            PRIMARY,
            "gpt-5.2-codex",
        )
        .await
        .unwrap_err();
        assert!(matches!(
            *unreadable.cause,
            ProviderSwitchPlanCause::Invalid(_)
        ));
    }
}
