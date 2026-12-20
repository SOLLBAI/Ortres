use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::provider_options::ModelSelection;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSelectionTransitionInput {
    pub current: ModelSelection,
    pub target: ModelSelection,
    pub session_capabilities: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderSelectionTransitionPlan {
    ApplyOnNextTurn,
    RestartSession,
    CreateWithHandoff,
    Reject { reason: String },
}

pub fn turn_scoped_selection_transition() -> ProviderSelectionTransitionPlan {
    ProviderSelectionTransitionPlan::ApplyOnNextTurn
}

pub fn acp_selection_transition(
    input: ProviderSelectionTransitionInput,
) -> ProviderSelectionTransitionPlan {
    if input.current.model != input.target.model
        && !supports_model_switch_in_session(&input.session_capabilities)
    {
        return ProviderSelectionTransitionPlan::Reject {
            reason: "The active ACP session does not expose a model-switch capability.".to_string(),
        };
    }
    ProviderSelectionTransitionPlan::ApplyOnNextTurn
}

fn supports_model_switch_in_session(session_capabilities: &Value) -> bool {
    session_capabilities
        .get("sessions")
        .and_then(|sessions| sessions.get("supportsModelSwitchInSession"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;
    use crate::provider_options::OptionValue;
    use crate::provider_options::ProviderOptionSelection;

    fn selection(model: &str) -> ModelSelection {
        ModelSelection {
            instance_id: "instance".to_string(),
            model: model.to_string(),
            options: None,
        }
    }

    fn capabilities(supports_model_switch_in_session: bool) -> Value {
        json!({
            "sessions": {
                "supportsMultipleProviderThreadsPerSession": false,
                "supportsModelSwitchInSession": supports_model_switch_in_session,
                "supportsProviderSwitchingViaHandoff": false,
                "supportsRuntimeModeSwitchInSession": false,
                "pendingRequestsSurviveRestart": false
            }
        })
    }

    fn input(
        model: &str,
        target_model: &str,
        supports_switch: bool,
    ) -> ProviderSelectionTransitionInput {
        ProviderSelectionTransitionInput {
            current: selection(model),
            target: selection(target_model),
            session_capabilities: capabilities(supports_switch),
        }
    }

    #[test]
    fn turn_scoped_selection_applies_on_next_turn() {
        let plan = turn_scoped_selection_transition();
        assert_eq!(plan, ProviderSelectionTransitionPlan::ApplyOnNextTurn);
        assert_eq!(
            serde_json::to_value(plan).unwrap(),
            json!({ "type": "apply_on_next_turn" })
        );
    }

    #[test]
    fn acp_unchanged_model_applies_even_without_switch_capability() {
        let plan = acp_selection_transition(input("model-a", "model-a", false));
        assert_eq!(plan, ProviderSelectionTransitionPlan::ApplyOnNextTurn);
    }

    #[test]
    fn acp_changed_model_applies_when_switch_capability_is_supported() {
        let plan = acp_selection_transition(input("model-a", "model-b", true));
        assert_eq!(plan, ProviderSelectionTransitionPlan::ApplyOnNextTurn);
    }

    #[test]
    fn acp_changed_model_rejects_without_switch_capability() {
        let plan = acp_selection_transition(input("model-a", "model-b", false));
        assert_eq!(
            plan,
            ProviderSelectionTransitionPlan::Reject {
                reason: "The active ACP session does not expose a model-switch capability."
                    .to_string()
            }
        );
        assert_eq!(
            serde_json::to_value(plan).unwrap(),
            json!({
                "type": "reject",
                "reason": "The active ACP session does not expose a model-switch capability."
            })
        );
    }

    #[test]
    fn acp_ignores_option_only_selection_changes() {
        let mut current = selection("model-a");
        current.options = Some(vec![ProviderOptionSelection {
            id: "effort".to_string(),
            value: OptionValue::String("low".to_string()),
        }]);
        let plan = acp_selection_transition(ProviderSelectionTransitionInput {
            current,
            target: selection("model-a"),
            session_capabilities: capabilities(false),
        });
        assert_eq!(plan, ProviderSelectionTransitionPlan::ApplyOnNextTurn);
    }

    #[test]
    fn selection_transition_input_deserializes_camel_case_wire_shape() {
        let input: ProviderSelectionTransitionInput = serde_json::from_value(json!({
            "current": { "instanceId": "instance", "model": "model-a" },
            "target": { "instanceId": "instance", "model": "model-b" },
            "sessionCapabilities": {
                "sessions": { "supportsModelSwitchInSession": true }
            }
        }))
        .unwrap();
        assert_eq!(input.current.model, "model-a");
        assert_eq!(input.target.model, "model-b");
        assert_eq!(
            acp_selection_transition(input),
            ProviderSelectionTransitionPlan::ApplyOnNextTurn
        );
    }
}
