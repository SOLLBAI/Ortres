use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::provider_options::ModelSelection;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeMode {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderInteractionMode {
    Default,
    Plan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrchestrationV2Actor {
    User,
    Agent,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrchestrationV2CreationSource {
    Web,
    Mobile,
    Mcp,
    Provider,
    Server,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProviderApprovalDecision {
    Accept,
    AcceptForSession,
    AcceptAlways,
    Decline,
    Cancel,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2RuntimeWorkspaceFolder {
    pub name: String,
    pub path: String,
    pub is_git_repository: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2RuntimeWorkspace {
    pub folders: Vec<ProviderAdapterV2RuntimeWorkspaceFolder>,
    pub extra_roots: Vec<String>,
}

fn deserialize_present<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2RuntimePolicy {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
    pub cwd: Option<String>,
    /// `Some(Value::Null)` is a sent `null`, which policy checks do not read as absent.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub approval_policy: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub sandbox_policy: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runtime_mode: Option<RuntimeMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<ProviderAdapterV2RuntimeWorkspace>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2TurnMessage {
    pub message_id: String,
    pub text: String,
    pub attachments: Vec<Value>,
    pub created_by: OrchestrationV2Actor,
    pub creation_source: OrchestrationV2CreationSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2AppContextEntry {
    pub key: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted: Option<bool>,
}

/// `promptSuggestions`: the Labs flag, read anew at every sample.
#[derive(Clone)]
pub struct PromptSuggestionsFlag(
    pub std::sync::Arc<dyn Fn() -> futures::future::BoxFuture<'static, bool> + Send + Sync>,
);

impl std::fmt::Debug for PromptSuggestionsFlag {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PromptSuggestionsFlag")
    }
}

impl PartialEq for PromptSuggestionsFlag {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2OpenSessionInput {
    pub thread_id: String,
    pub provider_session_id: String,
    pub model_selection: ModelSelection,
    pub runtime_policy: ProviderAdapterV2RuntimePolicy,
    #[serde(skip)]
    pub prompt_suggestions: Option<PromptSuggestionsFlag>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_from_session: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_native_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_provider_item_identity_version: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2EnsureThreadInput {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub model_selection: ModelSelection,
    pub runtime_policy: ProviderAdapterV2RuntimePolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_provider_thread: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_new_native_thread: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2TurnInput {
    pub app_thread: Value,
    pub thread_id: String,
    pub run_id: String,
    pub run_ordinal: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_thread_has_turns: Option<bool>,
    pub provider_turn_ordinal: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_continuation_of_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<bool>,
    pub attempt_id: String,
    pub root_node_id: String,
    pub provider_thread: Value,
    pub message: ProviderAdapterV2TurnMessage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_context_length: Option<usize>,
    pub model_selection: ModelSelection,
    pub runtime_policy: ProviderAdapterV2RuntimePolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_context: Option<Vec<ProviderAdapterV2AppContextEntry>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2ResumeTurnInput {
    pub app_thread: Value,
    pub thread_id: String,
    pub run_id: String,
    pub run_ordinal: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_thread_has_turns: Option<bool>,
    pub provider_turn_ordinal: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_continuation_of_run_id: Option<String>,
    pub attempt_id: String,
    pub root_node_id: String,
    pub provider_thread: Value,
    pub message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_context_length: Option<usize>,
    pub model_selection: ModelSelection,
    pub runtime_policy: ProviderAdapterV2RuntimePolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_context: Option<Vec<ProviderAdapterV2AppContextEntry>>,
}

pub fn resume_turn_input(input: ProviderAdapterV2ResumeTurnInput) -> ProviderAdapterV2TurnInput {
    ProviderAdapterV2TurnInput {
        app_thread: input.app_thread,
        thread_id: input.thread_id,
        run_id: input.run_id,
        run_ordinal: input.run_ordinal,
        native_thread_has_turns: input.native_thread_has_turns,
        provider_turn_ordinal: input.provider_turn_ordinal,
        restart_continuation_of_run_id: input.restart_continuation_of_run_id,
        resume: Some(true),
        attempt_id: input.attempt_id,
        root_node_id: input.root_node_id,
        provider_thread: input.provider_thread,
        message: ProviderAdapterV2TurnMessage {
            message_id: input.message_id,
            text: String::new(),
            attachments: Vec::new(),
            created_by: OrchestrationV2Actor::User,
            creation_source: OrchestrationV2CreationSource::Server,
            scheduled_task_id: None,
            sender_thread_id: None,
        },
        inline_context_length: input.inline_context_length,
        model_selection: input.model_selection,
        runtime_policy: input.runtime_policy,
        app_context: input.app_context,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2SteerInput {
    pub thread_id: String,
    pub run_id: String,
    pub provider_thread: Value,
    pub provider_turn_id: String,
    pub message: ProviderAdapterV2TurnMessage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_context: Option<Vec<ProviderAdapterV2AppContextEntry>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2InterruptInput {
    pub provider_thread: Value,
    pub provider_turn_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_runtime_restart: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2RuntimeRequestResponseInput {
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ProviderApprovalDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<Value>,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::provider_options::{OptionValue, ProviderOptionSelection};

    fn model_selection() -> ModelSelection {
        ModelSelection {
            instance_id: "claude".to_owned(),
            model: "claude-sonnet-4-5".to_owned(),
            options: Some(vec![ProviderOptionSelection {
                id: "effort".to_owned(),
                value: OptionValue::String("high".to_owned()),
            }]),
        }
    }

    fn runtime_policy() -> ProviderAdapterV2RuntimePolicy {
        ProviderAdapterV2RuntimePolicy {
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: ProviderInteractionMode::Plan,
            cwd: Some("/repo".to_owned()),
            approval_policy: Some(json!({ "mode": "never" })),
            sandbox_policy: None,
            max_runtime_mode: Some(RuntimeMode::AutoAcceptEdits),
            workspace: Some(ProviderAdapterV2RuntimeWorkspace {
                folders: vec![ProviderAdapterV2RuntimeWorkspaceFolder {
                    name: "web".to_owned(),
                    path: "/repo/web".to_owned(),
                    is_git_repository: true,
                }],
                extra_roots: vec!["/tmp/shared".to_owned()],
            }),
        }
    }

    fn turn_message() -> ProviderAdapterV2TurnMessage {
        ProviderAdapterV2TurnMessage {
            message_id: "message-1".to_owned(),
            text: "hello".to_owned(),
            attachments: vec![json!({ "type": "file", "path": "/repo/a.txt" })],
            created_by: OrchestrationV2Actor::User,
            creation_source: OrchestrationV2CreationSource::Web,
            scheduled_task_id: None,
            sender_thread_id: None,
        }
    }

    #[test]
    fn runtime_policy_round_trips_and_keeps_null_cwd() {
        let policy = ProviderAdapterV2RuntimePolicy {
            cwd: None,
            approval_policy: None,
            sandbox_policy: None,
            max_runtime_mode: None,
            workspace: None,
            ..runtime_policy()
        };
        let encoded = serde_json::to_value(&policy).unwrap();
        assert_eq!(
            encoded,
            json!({
                "runtimeMode": "full-access",
                "interactionMode": "plan",
                "cwd": null,
            })
        );
        let decoded: ProviderAdapterV2RuntimePolicy = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, policy);
    }

    #[test]
    fn runtime_policy_keeps_null_policies_apart_from_absent_ones() {
        let encoded = json!({
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "cwd": null,
            "approvalPolicy": null,
            "sandboxPolicy": null,
        });
        let policy: ProviderAdapterV2RuntimePolicy =
            serde_json::from_value(encoded.clone()).unwrap();
        assert_eq!(policy.approval_policy, Some(Value::Null));
        assert_eq!(policy.sandbox_policy, Some(Value::Null));
        assert_eq!(serde_json::to_value(&policy).unwrap(), encoded);
    }

    #[test]
    fn runtime_policy_round_trips_all_fields() {
        let policy = runtime_policy();
        let encoded = serde_json::to_value(&policy).unwrap();
        assert_eq!(encoded["approvalPolicy"], json!({ "mode": "never" }));
        assert_eq!(encoded["maxRuntimeMode"], json!("auto-accept-edits"));
        assert_eq!(
            encoded["workspace"]["folders"][0],
            json!({
                "name": "web",
                "path": "/repo/web",
                "isGitRepository": true,
            })
        );
        assert_eq!(encoded["workspace"]["extraRoots"], json!(["/tmp/shared"]));
        assert_eq!(
            serde_json::from_value::<ProviderAdapterV2RuntimePolicy>(encoded).unwrap(),
            policy
        );
    }

    #[test]
    fn runtime_workspace_aliases_deserialize() {
        let workspace: crate::runtime_instructions::RuntimeWorkspace =
            serde_json::from_value(json!({
                "folders": [{ "name": "app", "path": "/repo", "isGitRepository": false }],
                "extraRoots": [],
            }))
            .unwrap();
        assert_eq!(
            workspace.folders[0],
            crate::runtime_instructions::WorkspaceFolder {
                name: "app".to_owned(),
                path: "/repo".to_owned(),
                is_git_repository: false,
            }
        );
    }

    #[test]
    fn open_session_input_round_trips() {
        let input = ProviderAdapterV2OpenSessionInput {
            thread_id: "thread-1".to_owned(),
            provider_session_id: "session-1".to_owned(),
            model_selection: model_selection(),
            runtime_policy: runtime_policy(),
            prompt_suggestions: None,
            resume_from_session: Some(json!({ "id": "session-0" })),
            initial_native_thread_id: Some("native-1".to_owned()),
            initial_provider_item_identity_version: Some(2),
        };
        let encoded = serde_json::to_value(&input).unwrap();
        assert_eq!(encoded["threadId"], json!("thread-1"));
        assert_eq!(encoded["providerSessionId"], json!("session-1"));
        assert_eq!(encoded["initialProviderItemIdentityVersion"], json!(2));
        assert_eq!(
            serde_json::from_value::<ProviderAdapterV2OpenSessionInput>(encoded).unwrap(),
            input
        );
    }

    #[test]
    fn open_session_input_omits_optional_fields() {
        let input = ProviderAdapterV2OpenSessionInput {
            thread_id: "thread-1".to_owned(),
            provider_session_id: "session-1".to_owned(),
            model_selection: model_selection(),
            runtime_policy: runtime_policy(),
            prompt_suggestions: None,
            resume_from_session: None,
            initial_native_thread_id: None,
            initial_provider_item_identity_version: None,
        };
        let encoded = serde_json::to_value(&input).unwrap();
        let object = encoded.as_object().unwrap();
        assert!(!object.contains_key("promptSuggestions"));
        assert!(!object.contains_key("resumeFromSession"));
        assert!(!object.contains_key("initialNativeThreadId"));
        assert!(!object.contains_key("initialProviderItemIdentityVersion"));
    }

    #[test]
    fn ensure_thread_input_round_trips() {
        let input = ProviderAdapterV2EnsureThreadInput {
            thread_id: "thread-1".to_owned(),
            title: Some("Fix tests".to_owned()),
            model_selection: model_selection(),
            runtime_policy: runtime_policy(),
            provider_session_id: Some("session-1".to_owned()),
            existing_provider_thread: Some(json!({ "id": "provider-thread-1" })),
            force_new_native_thread: Some(true),
        };
        let encoded = serde_json::to_value(&input).unwrap();
        assert_eq!(encoded["forceNewNativeThread"], json!(true));
        assert_eq!(
            serde_json::from_value::<ProviderAdapterV2EnsureThreadInput>(encoded).unwrap(),
            input
        );
    }

    #[test]
    fn turn_input_round_trips() {
        let input = ProviderAdapterV2TurnInput {
            app_thread: json!({ "id": "app-thread-1" }),
            thread_id: "thread-1".to_owned(),
            run_id: "run-1".to_owned(),
            run_ordinal: 3,
            native_thread_has_turns: Some(true),
            provider_turn_ordinal: 2,
            restart_continuation_of_run_id: Some("run-0".to_owned()),
            resume: Some(true),
            attempt_id: "attempt-1".to_owned(),
            root_node_id: "node-1".to_owned(),
            provider_thread: json!({ "id": "provider-thread-1" }),
            message: turn_message(),
            inline_context_length: Some(14),
            model_selection: model_selection(),
            runtime_policy: runtime_policy(),
            app_context: Some(vec![ProviderAdapterV2AppContextEntry {
                key: "mcp-note".to_owned(),
                text: "Use the shared client".to_owned(),
                trusted: Some(true),
            }]),
        };
        let encoded = serde_json::to_value(&input).unwrap();
        assert_eq!(encoded["runOrdinal"], json!(3));
        assert_eq!(encoded["providerTurnOrdinal"], json!(2));
        assert_eq!(encoded["message"]["messageId"], json!("message-1"));
        assert_eq!(encoded["message"]["createdBy"], json!("user"));
        assert_eq!(encoded["appContext"][0]["trusted"], json!(true));
        assert_eq!(
            serde_json::from_value::<ProviderAdapterV2TurnInput>(encoded).unwrap(),
            input
        );
    }

    #[test]
    fn resume_turn_input_builds_resume_turn() {
        let resume_input = ProviderAdapterV2ResumeTurnInput {
            app_thread: json!({ "id": "app-thread-1" }),
            thread_id: "thread-1".to_owned(),
            run_id: "run-1".to_owned(),
            run_ordinal: 4,
            native_thread_has_turns: Some(true),
            provider_turn_ordinal: 2,
            restart_continuation_of_run_id: Some("run-0".to_owned()),
            attempt_id: "attempt-1".to_owned(),
            root_node_id: "node-1".to_owned(),
            provider_thread: json!({ "id": "provider-thread-1" }),
            message_id: "message-2".to_owned(),
            inline_context_length: Some(0),
            model_selection: model_selection(),
            runtime_policy: runtime_policy(),
            app_context: Some(vec![ProviderAdapterV2AppContextEntry {
                key: "note".to_owned(),
                text: "text".to_owned(),
                trusted: None,
            }]),
        };
        let turn = resume_turn_input(resume_input.clone());
        assert_eq!(turn.resume, Some(true));
        assert_eq!(turn.run_id, resume_input.run_id);
        assert_eq!(turn.inline_context_length, Some(0));
        assert_eq!(
            turn.message,
            ProviderAdapterV2TurnMessage {
                message_id: "message-2".to_owned(),
                text: String::new(),
                attachments: Vec::new(),
                created_by: OrchestrationV2Actor::User,
                creation_source: OrchestrationV2CreationSource::Server,
                scheduled_task_id: None,
                sender_thread_id: None,
            }
        );
        let encoded = serde_json::to_value(&turn).unwrap();
        assert_eq!(encoded["resume"], json!(true));
        assert_eq!(
            encoded["message"],
            json!({
                "messageId": "message-2",
                "text": "",
                "attachments": [],
                "createdBy": "user",
                "creationSource": "server",
            })
        );
    }

    #[test]
    fn steer_interrupt_and_response_inputs_round_trip() {
        let steer = ProviderAdapterV2SteerInput {
            thread_id: "thread-1".to_owned(),
            run_id: "run-1".to_owned(),
            provider_thread: json!({ "id": "provider-thread-1" }),
            provider_turn_id: "turn-1".to_owned(),
            message: turn_message(),
            model_selection: Some(model_selection()),
            app_context: None,
        };
        assert_eq!(
            serde_json::from_value::<ProviderAdapterV2SteerInput>(
                serde_json::to_value(&steer).unwrap()
            )
            .unwrap(),
            steer
        );

        let interrupt = ProviderAdapterV2InterruptInput {
            provider_thread: json!({ "id": "provider-thread-1" }),
            provider_turn_id: "turn-1".to_owned(),
            request_runtime_restart: Some(true),
        };
        assert_eq!(
            serde_json::from_value::<ProviderAdapterV2InterruptInput>(
                serde_json::to_value(&interrupt).unwrap()
            )
            .unwrap(),
            interrupt
        );

        let response = ProviderAdapterV2RuntimeRequestResponseInput {
            request_id: "request-1".to_owned(),
            decision: Some(ProviderApprovalDecision::AcceptForSession),
            feedback: Some("approved".to_owned()),
            answers: Some(json!({ "question": "yes" })),
        };
        let encoded = serde_json::to_value(&response).unwrap();
        assert_eq!(encoded["decision"], json!("acceptForSession"));
        assert_eq!(
            serde_json::from_value::<ProviderAdapterV2RuntimeRequestResponseInput>(encoded)
                .unwrap(),
            response
        );
    }

    #[test]
    fn response_input_omits_optional_fields() {
        let response = ProviderAdapterV2RuntimeRequestResponseInput {
            request_id: "request-1".to_owned(),
            decision: None,
            feedback: None,
            answers: None,
        };
        let encoded = serde_json::to_value(&response).unwrap();
        assert_eq!(encoded, json!({ "requestId": "request-1" }));
    }

    #[test]
    fn enum_wire_values_match_contracts() {
        assert_eq!(
            serde_json::to_value(RuntimeMode::ApprovalRequired).unwrap(),
            json!("approval-required")
        );
        assert_eq!(
            serde_json::to_value(RuntimeMode::AutoAcceptEdits).unwrap(),
            json!("auto-accept-edits")
        );
        assert_eq!(
            serde_json::to_value(ProviderApprovalDecision::AcceptAlways).unwrap(),
            json!("acceptAlways")
        );
        assert_eq!(
            serde_json::to_value(OrchestrationV2CreationSource::Mcp).unwrap(),
            json!("mcp")
        );
    }
}
