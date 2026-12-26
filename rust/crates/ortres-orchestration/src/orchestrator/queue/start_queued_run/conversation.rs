use super::QueuedStart;
use crate::orchestrator::prelude::*;
use crate::provider_session_transition_policy::ProviderSessionTransition;
use crate::provider_switch_service::ProviderSwitchPlanV2;

/// The native conversation a queued run goes on with, and what the thread leaves for it.
pub(super) struct QueuedConversation<'a> {
    /// `queuedProviderThread`: an existing row, or a new one.
    pub provider_thread: Value,
    /// The conversation of another instance that this one resumes: `canResumeAcrossInstances`.
    pub resumed_from: Option<&'a Value>,
    pub switch_plan: Option<ProviderSwitchPlanV2>,
    pub selection_changed: bool,
    pub sessions_to_detach: Vec<&'a Value>,
    /// Sessions that a restart would end while they still work in the background.
    pub busy_session_ids: Vec<&'a str>,
}

impl QueuedConversation<'_> {
    /// Whether the start releases this session.
    pub(super) fn releases(&self, provider_session_id: &str) -> bool {
        self.switch_plan.as_ref().is_some_and(|plan| {
            plan.release_provider_session_ids
                .iter()
                .any(|id| id == provider_session_id)
        })
    }

    /// `deliveryProviderThread`.
    pub(super) fn delivery_provider_thread(&self) -> Value {
        let Some(resumed) = self.resumed_from else {
            return self.provider_thread.clone();
        };
        spread(
            &self.provider_thread,
            json!({
                "status": resumed["status"],
                "nativeThreadRef": resumed["nativeThreadRef"],
                "nativeConversationHeadRef": resumed["nativeConversationHeadRef"],
                "nativeMetadata": resumed["nativeMetadata"],
            }),
        )
    }
}

impl<'a> QueuedStart<'a> {
    fn is_on_target_instance(&self, row: &Value) -> bool {
        text(row, "providerInstanceId") == Some(self.instance_id())
    }

    /// `queuedProviderThread`. `active` is the thread's conversation for this message.
    fn provider_thread(&self, active: Option<&Value>, driver: &str) -> Value {
        let (projection, boundary) = (self.projection, self.context_boundary);
        let stored = self.stored_provider_thread;
        let on_stored_instance = self.is_on_target_instance(stored);
        // A run queued before a fresh run started is bound to the conversation that run left behind.
        let follows_latest_context = !self.fresh_context
            && (follows_current_conversation(Some(self.message))
                || !on_stored_instance
                || provider_thread_predates_boundary(stored, boundary));
        let target = if follows_latest_context {
            active
                .filter(|active| {
                    self.is_on_target_instance(active)
                        && !provider_thread_predates_boundary(active, boundary)
                })
                .or_else(|| {
                    root_provider_threads_for_provider(projection, self.instance_id())
                        .first()
                        .copied()
                })
        } else {
            // The reserved row belongs to the instance the run queued on, which may have changed.
            let is_unused = on_stored_instance
                && stored["firstRunOrdinal"].is_null()
                && stored["nativeThreadRef"].is_null();
            (!self.fresh_context || is_unused).then_some(stored)
        };
        if let Some(target) = target {
            return target.clone();
        }
        let run_id = self.run_id();
        // The queue reserved `pending:<run>` for this run; another run may have taken it. An edit
        // that moved the run to another instance of the same driver must not replace that row.
        let native_thread_id = if self.fresh_context {
            format!("pending:{run_id}:fresh")
        } else if on_stored_instance {
            format!("pending:{run_id}")
        } else {
            format!("pending:{run_id}:{}", self.instance_id())
        };
        json!({
            "id": derive::provider_thread(driver, None, &native_thread_id),
            "driver": driver,
            "providerInstanceId": self.instance_id(),
            "providerSessionId": null,
            "appThreadId": self.thread_id(),
            "ownerNodeId": null,
            "nativeThreadRef": null,
            "nativeConversationHeadRef": null,
            "status": "not_loaded",
            "firstRunOrdinal": null,
            "lastRunOrdinal": null,
            "handoffIds": [],
            "forkedFrom": null,
            "createdAt": self.now,
            "updatedAt": self.now,
        })
    }
}

impl Orchestrator {
    pub(super) async fn queued_conversation<'a>(
        &self,
        start: &QueuedStart<'a>,
        driver: &str,
    ) -> Dispatched<QueuedConversation<'a>> {
        let projection = start.projection;
        let model_selection = &start.run["modelSelection"];
        let active = dispatch_provider_thread(projection, start.message, start.fresh_context);
        let selection_changed =
            !model_selections_equal(&projection.thread["modelSelection"], model_selection);
        // The picker may already have moved ahead of the native conversation.
        let switched_from = active.filter(|active| {
            follows_current_conversation(Some(start.message))
                && !start.is_on_target_instance(active)
        });
        let switch_plan = if selection_changed || switched_from.is_some() {
            let mut classified = projection_value(projection);
            if let Some(active) = switched_from {
                classified["thread"]["modelSelection"]["instanceId"] =
                    active["providerInstanceId"].clone();
            }
            let plan = self
                .provider_switch_service
                .plan(&classified, model_selection)
                .await
                .map_err(map_dispatch_error(start.command))?;
            Some(plan)
        } else {
            None
        };
        let resumed_from = active.filter(|active| {
            !start.fresh_context
                && !active["nativeThreadRef"].is_null()
                && switch_plan.as_ref().is_some_and(|plan| {
                    plan.instance_changed
                        && plan.transition == ProviderSessionTransition::RestartAndResume
                })
        });
        let mut conversation = QueuedConversation {
            provider_thread: start.provider_thread(active, driver),
            resumed_from,
            switch_plan,
            selection_changed,
            sessions_to_detach: Vec::new(),
            busy_session_ids: Vec::new(),
        };
        let released: Vec<&Value> = projection
            .provider_sessions
            .iter()
            .filter(|session| {
                !matches!(text(session, "status"), Some("stopped" | "error"))
                    && conversation.releases(required(session, "id"))
            })
            .collect();
        let released_by_fresh_context = if start.fresh_context {
            sessions_released_by_fresh_context(&projection.provider_sessions, active)
        } else {
            Vec::new()
        };
        for session in unique_sessions(released.into_iter().chain(released_by_fresh_context)) {
            if self
                .session_has_background_work(session, &projection.provider_threads)
                .await
            {
                conversation.busy_session_ids.push(required(session, "id"));
            } else {
                conversation.sessions_to_detach.push(session);
            }
        }
        Ok(conversation)
    }
}
