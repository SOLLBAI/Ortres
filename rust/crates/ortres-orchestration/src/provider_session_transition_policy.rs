use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderDriverKind {
    #[serde(rename = "codex")]
    Codex,
    #[serde(rename = "claude")]
    Claude,
    #[serde(rename = "cursor")]
    Cursor,
    #[serde(rename = "opencode")]
    OpenCode,
    #[serde(rename = "acp")]
    Acp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderContinuationIdentity {
    pub driver_kind: ProviderDriverKind,
    pub continuation_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSelection {
    pub instance_id: String,
    pub model: String,
}

fn model_selections_equal(a: &ModelSelection, b: &ModelSelection) -> bool {
    a.instance_id == b.instance_id && a.model == b.model
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeMode {
    #[serde(rename = "approval-required")]
    ApprovalRequired,
    #[serde(rename = "auto-accept-edits")]
    AutoAcceptEdits,
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "full-access")]
    FullAccess,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderInteractionMode {
    Default,
    Plan,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ProviderSessionTransition {
    #[serde(rename = "reuse")]
    Reuse,
    #[serde(rename = "switch_model_in_session")]
    SwitchModelInSession,
    #[serde(rename = "restart_and_resume")]
    RestartAndResume,
    #[serde(rename = "create_with_handoff")]
    CreateWithHandoff,
    #[serde(rename = "reject")]
    Reject { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSessionTransitionState {
    pub driver: ProviderDriverKind,
    pub continuation_identity: ProviderContinuationIdentity,
    pub model_selection: ModelSelection,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
    pub workspace: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSessionTransitionTarget {
    pub driver: ProviderDriverKind,
    pub continuation_identity: ProviderContinuationIdentity,
    pub model_selection: ModelSelection,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
    pub workspace: String,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ProviderSelectionTransitionPlan {
    #[serde(rename = "create_with_handoff")]
    CreateWithHandoff,
    #[serde(rename = "reject")]
    Reject { reason: String },
    #[serde(rename = "apply_on_next_turn")]
    ApplyOnNextTurn,
    #[serde(rename = "restart_session")]
    RestartSession,
}

pub struct DecideProviderSessionTransitionInput {
    pub current: Option<ProviderSessionTransitionState>,
    pub target: ProviderSessionTransitionTarget,
    pub selection_transition: Option<ProviderSelectionTransitionPlan>,
}

pub fn decide_provider_session_transition(
    input: DecideProviderSessionTransitionInput,
) -> ProviderSessionTransition {
    if !input.target.available {
        return ProviderSessionTransition::Reject {
            reason: "The target provider instance is unavailable.".to_string(),
        };
    }
    let current = match input.current {
        None => return ProviderSessionTransition::CreateWithHandoff,
        Some(c) => c,
    };

    let continuation_compatible = current.continuation_identity.driver_kind
        == input.target.continuation_identity.driver_kind
        && current.continuation_identity.continuation_key
            == input.target.continuation_identity.continuation_key;
    if !continuation_compatible || current.driver != input.target.driver {
        return ProviderSessionTransition::CreateWithHandoff;
    }

    let instance_changed =
        current.model_selection.instance_id != input.target.model_selection.instance_id;
    let runtime_changed = current.runtime_mode != input.target.runtime_mode;
    let workspace_changed = current.workspace != input.target.workspace;
    let selection_changed =
        !model_selections_equal(&current.model_selection, &input.target.model_selection);

    if selection_changed && !instance_changed {
        match &input.selection_transition {
            Some(ProviderSelectionTransitionPlan::CreateWithHandoff) => {
                return ProviderSessionTransition::CreateWithHandoff;
            }
            Some(ProviderSelectionTransitionPlan::Reject { reason }) => {
                return ProviderSessionTransition::Reject {
                    reason: reason.clone(),
                };
            }
            None => {
                return ProviderSessionTransition::Reject {
                    reason: "The provider adapter did not classify the selection change."
                        .to_string(),
                };
            }
            Some(ProviderSelectionTransitionPlan::ApplyOnNextTurn)
            | Some(ProviderSelectionTransitionPlan::RestartSession) => {}
        }
    }

    if instance_changed || runtime_changed || workspace_changed {
        return ProviderSessionTransition::RestartAndResume;
    }

    if selection_changed {
        match input.selection_transition {
            Some(ProviderSelectionTransitionPlan::ApplyOnNextTurn) => {
                return ProviderSessionTransition::SwitchModelInSession;
            }
            Some(ProviderSelectionTransitionPlan::RestartSession) => {
                return ProviderSessionTransition::RestartAndResume;
            }
            _ => {}
        }
    }

    // Apply interaction mode on the next turn.
    ProviderSessionTransition::Reuse
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(
        driver: ProviderDriverKind,
        key: &str,
        instance: &str,
        model: &str,
        runtime: RuntimeMode,
        workspace: &str,
    ) -> ProviderSessionTransitionState {
        ProviderSessionTransitionState {
            driver: driver.clone(),
            continuation_identity: ProviderContinuationIdentity {
                driver_kind: driver,
                continuation_key: key.to_string(),
            },
            model_selection: ModelSelection {
                instance_id: instance.to_string(),
                model: model.to_string(),
            },
            runtime_mode: runtime,
            interaction_mode: ProviderInteractionMode::Default,
            workspace: workspace.to_string(),
        }
    }

    fn target(
        driver: ProviderDriverKind,
        key: &str,
        instance: &str,
        model: &str,
        runtime: RuntimeMode,
        workspace: &str,
        available: bool,
    ) -> ProviderSessionTransitionTarget {
        ProviderSessionTransitionTarget {
            driver: driver.clone(),
            continuation_identity: ProviderContinuationIdentity {
                driver_kind: driver,
                continuation_key: key.to_string(),
            },
            model_selection: ModelSelection {
                instance_id: instance.to_string(),
                model: model.to_string(),
            },
            runtime_mode: runtime,
            interaction_mode: ProviderInteractionMode::Default,
            workspace: workspace.to_string(),
            available,
        }
    }

    #[test]
    fn unavailable_target_rejects() {
        let input = DecideProviderSessionTransitionInput {
            current: None,
            target: target(
                ProviderDriverKind::Codex,
                "k",
                "i1",
                "m1",
                RuntimeMode::FullAccess,
                "/w",
                false,
            ),
            selection_transition: None,
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::Reject {
                reason: "The target provider instance is unavailable.".to_string()
            }
        );
    }

    #[test]
    fn null_current_creates_with_handoff() {
        let input = DecideProviderSessionTransitionInput {
            current: None,
            target: target(
                ProviderDriverKind::Codex,
                "k",
                "i1",
                "m1",
                RuntimeMode::FullAccess,
                "/w",
                true,
            ),
            selection_transition: None,
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::CreateWithHandoff
        );
    }

    #[test]
    fn continuation_incompatible_creates_with_handoff() {
        let cur = state(
            ProviderDriverKind::Codex,
            "k1",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w",
        );
        let input = DecideProviderSessionTransitionInput {
            current: Some(cur),
            target: target(
                ProviderDriverKind::Codex,
                "k2",
                "i1",
                "m1",
                RuntimeMode::FullAccess,
                "/w",
                true,
            ),
            selection_transition: None,
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::CreateWithHandoff
        );
    }

    #[test]
    fn driver_mismatch_creates_with_handoff() {
        let cur = state(
            ProviderDriverKind::Codex,
            "k",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w",
        );
        let input = DecideProviderSessionTransitionInput {
            current: Some(cur),
            target: target(
                ProviderDriverKind::Claude,
                "k",
                "i1",
                "m1",
                RuntimeMode::FullAccess,
                "/w",
                true,
            ),
            selection_transition: None,
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::CreateWithHandoff
        );
    }

    #[test]
    fn selection_changed_same_instance_no_transition_rejects() {
        let cur = state(
            ProviderDriverKind::Codex,
            "k",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w",
        );
        let input = DecideProviderSessionTransitionInput {
            current: Some(cur),
            target: target(
                ProviderDriverKind::Codex,
                "k",
                "i1",
                "m2",
                RuntimeMode::FullAccess,
                "/w",
                true,
            ),
            selection_transition: None,
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::Reject {
                reason: "The provider adapter did not classify the selection change.".to_string()
            }
        );
    }

    #[test]
    fn selection_changed_create_with_handoff() {
        let cur = state(
            ProviderDriverKind::Codex,
            "k",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w",
        );
        let input = DecideProviderSessionTransitionInput {
            current: Some(cur),
            target: target(
                ProviderDriverKind::Codex,
                "k",
                "i1",
                "m2",
                RuntimeMode::FullAccess,
                "/w",
                true,
            ),
            selection_transition: Some(ProviderSelectionTransitionPlan::CreateWithHandoff),
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::CreateWithHandoff
        );
    }

    #[test]
    fn selection_changed_reject_with_reason() {
        let cur = state(
            ProviderDriverKind::Codex,
            "k",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w",
        );
        let input = DecideProviderSessionTransitionInput {
            current: Some(cur),
            target: target(
                ProviderDriverKind::Codex,
                "k",
                "i1",
                "m2",
                RuntimeMode::FullAccess,
                "/w",
                true,
            ),
            selection_transition: Some(ProviderSelectionTransitionPlan::Reject {
                reason: "nope".to_string(),
            }),
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::Reject {
                reason: "nope".to_string()
            }
        );
    }

    #[test]
    fn instance_changed_restart_and_resume() {
        let cur = state(
            ProviderDriverKind::Codex,
            "k",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w",
        );
        let input = DecideProviderSessionTransitionInput {
            current: Some(cur),
            target: target(
                ProviderDriverKind::Codex,
                "k",
                "i2",
                "m1",
                RuntimeMode::FullAccess,
                "/w",
                true,
            ),
            selection_transition: None,
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::RestartAndResume
        );
    }

    #[test]
    fn runtime_changed_restart_and_resume() {
        let cur = state(
            ProviderDriverKind::Codex,
            "k",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w",
        );
        let input = DecideProviderSessionTransitionInput {
            current: Some(cur),
            target: target(
                ProviderDriverKind::Codex,
                "k",
                "i1",
                "m1",
                RuntimeMode::ApprovalRequired,
                "/w",
                true,
            ),
            selection_transition: None,
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::RestartAndResume
        );
    }

    #[test]
    fn workspace_changed_restart_and_resume() {
        let cur = state(
            ProviderDriverKind::Codex,
            "k",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w1",
        );
        let input = DecideProviderSessionTransitionInput {
            current: Some(cur),
            target: target(
                ProviderDriverKind::Codex,
                "k",
                "i1",
                "m1",
                RuntimeMode::FullAccess,
                "/w2",
                true,
            ),
            selection_transition: None,
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::RestartAndResume
        );
    }

    #[test]
    fn selection_changed_apply_on_next_turn_switches_model() {
        let cur = state(
            ProviderDriverKind::Codex,
            "k",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w",
        );
        // need instanceChanged as well to bypass earlier block? Actually earlier block only when !instanceChanged.
        // Here instanceChanged = false? Wait target instance same i1, model m2, so selectionChanged true, instanceChanged false.
        // Earlier block handles selectionChanged && !instanceChanged, we need to go past it.
        // To reach second selectionChanged check, we need selectionTransition = apply_on_next_turn, which in earlier block would break (not return).
        // So this should reach second block and return switch_model_in_session? Let's test:
        // Actually earlier block: if selectionChanged && !instanceChanged, match transition:
        //   create_with_handoff => return create
        //   reject => return reject
        //   undefined => return reject
        //   apply_on_next_turn/restart_session => break (proceed)
        // Then instance/runtime/workspace changed check: instance false, runtime false, workspace false => proceed
        // Then second selectionChanged block: apply_on_next_turn => switch_model_in_session
        // So we need instance same, runtime same, workspace same, selection different, transition apply_on_next_turn
        let input = DecideProviderSessionTransitionInput {
            current: Some(cur),
            target: target(
                ProviderDriverKind::Codex,
                "k",
                "i1",
                "m2",
                RuntimeMode::FullAccess,
                "/w",
                true,
            ),
            selection_transition: Some(ProviderSelectionTransitionPlan::ApplyOnNextTurn),
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::SwitchModelInSession
        );
    }

    #[test]
    fn selection_changed_restart_session_restarts() {
        let cur = state(
            ProviderDriverKind::Codex,
            "k",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w",
        );
        let input = DecideProviderSessionTransitionInput {
            current: Some(cur),
            target: target(
                ProviderDriverKind::Codex,
                "k",
                "i1",
                "m2",
                RuntimeMode::FullAccess,
                "/w",
                true,
            ),
            selection_transition: Some(ProviderSelectionTransitionPlan::RestartSession),
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::RestartAndResume
        );
    }

    #[test]
    fn reuse_when_nothing_changed() {
        let cur = state(
            ProviderDriverKind::Codex,
            "k",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w",
        );
        let input = DecideProviderSessionTransitionInput {
            current: Some(cur),
            target: target(
                ProviderDriverKind::Codex,
                "k",
                "i1",
                "m1",
                RuntimeMode::FullAccess,
                "/w",
                true,
            ),
            selection_transition: None,
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::Reuse
        );
    }

    #[test]
    fn interaction_mode_change_reuses() {
        let mut cur = state(
            ProviderDriverKind::Codex,
            "k",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w",
        );
        cur.interaction_mode =
            crate::provider_session_transition_policy::ProviderInteractionMode::Plan;
        let mut tgt = target(
            ProviderDriverKind::Codex,
            "k",
            "i1",
            "m1",
            RuntimeMode::FullAccess,
            "/w",
            true,
        );
        tgt.interaction_mode =
            crate::provider_session_transition_policy::ProviderInteractionMode::Default;
        let input = DecideProviderSessionTransitionInput {
            current: Some(cur),
            target: tgt,
            selection_transition: None,
        };
        assert_eq!(
            decide_provider_session_transition(input),
            ProviderSessionTransition::Reuse
        );
    }
}
