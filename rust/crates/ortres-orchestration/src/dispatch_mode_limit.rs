use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeMode {
    #[serde(rename = "approval-required")]
    ApprovalRequired,
    #[serde(rename = "auto-accept-edits")]
    AutoAcceptEdits,
    Auto,
    #[serde(rename = "full-access")]
    FullAccess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderInteractionMode {
    Default,
    Plan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchModes {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchModeRefusal {
    pub thread_id: String,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
    pub mode: RefusalMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalMode {
    Runtime,
    Interaction,
}

#[derive(Debug, Clone)]
pub struct DispatchModeLimitValue {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
    pub refused: Option<DispatchModeRefusal>,
}

fn runtime_mode_rank(mode: RuntimeMode) -> u8 {
    match mode {
        RuntimeMode::ApprovalRequired => 0,
        RuntimeMode::AutoAcceptEdits => 1,
        RuntimeMode::Auto => 2,
        RuntimeMode::FullAccess => 3,
    }
}

pub fn is_runtime_mode_above(mode: RuntimeMode, ceiling: Option<RuntimeMode>) -> bool {
    if let Some(c) = ceiling {
        runtime_mode_rank(mode) > runtime_mode_rank(c)
    } else {
        false
    }
}

fn interaction_mode_rank(mode: ProviderInteractionMode) -> u8 {
    match mode {
        ProviderInteractionMode::Plan => 0,
        ProviderInteractionMode::Default => 1,
    }
}

pub fn exceeded_dispatch_mode_limit(
    limit: &DispatchModes,
    modes: &DispatchModes,
) -> Option<RefusalMode> {
    if is_runtime_mode_above(modes.runtime_mode, Some(limit.runtime_mode)) {
        Some(RefusalMode::Runtime)
    } else if interaction_mode_rank(modes.interaction_mode)
        > interaction_mode_rank(limit.interaction_mode)
    {
        Some(RefusalMode::Interaction)
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeModeCeiling {
    pub organization: String,
    pub max_runtime_mode: RuntimeMode,
}

pub fn narrow_to_ceiling(
    limit: Option<DispatchModes>,
    ceiling: Option<&RuntimeModeCeiling>,
) -> Option<DispatchModes> {
    match (limit, ceiling) {
        (Some(l), Some(c)) if is_runtime_mode_above(l.runtime_mode, Some(c.max_runtime_mode)) => {
            Some(DispatchModes {
                runtime_mode: c.max_runtime_mode,
                interaction_mode: l.interaction_mode,
            })
        }
        (limit, _) => limit,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeModeCeilingRefusal {
    pub thread_id: String,
    pub runtime_mode: RuntimeMode,
    pub refused: CeilingRefused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CeilingRefused {
    Mode,
    Turn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrchestrationV2DomainEventType {
    ThreadCreated,
    ThreadRuntimeModeUpdated,
    RunCreated,
    RunAttemptCreated,
    Other,
}

#[derive(Debug, Clone)]
pub struct OrchestrationV2DomainEvent {
    pub event_type: OrchestrationV2DomainEventType,
    pub thread_id: String,
    pub runtime_mode: Option<RuntimeMode>,
}

pub fn runtime_mode_ceiling_refusal(
    max_runtime_mode: RuntimeMode,
    events: &[OrchestrationV2DomainEvent],
    runtime_modes: &HashMap<String, RuntimeMode>,
) -> Option<RuntimeModeCeilingRefusal> {
    let mut planned: HashMap<String, RuntimeMode> = runtime_modes.clone();
    for event in events {
        match event.event_type {
            OrchestrationV2DomainEventType::ThreadCreated
            | OrchestrationV2DomainEventType::ThreadRuntimeModeUpdated => {
                if let Some(rm) = event.runtime_mode {
                    planned.insert(event.thread_id.clone(), rm);
                    if is_runtime_mode_above(rm, Some(max_runtime_mode)) {
                        return Some(RuntimeModeCeilingRefusal {
                            thread_id: event.thread_id.clone(),
                            runtime_mode: rm,
                            refused: CeilingRefused::Mode,
                        });
                    }
                }
            }
            OrchestrationV2DomainEventType::RunCreated
            | OrchestrationV2DomainEventType::RunAttemptCreated => {
                if let Some(rm) = planned.get(&event.thread_id) {
                    if is_runtime_mode_above(*rm, Some(max_runtime_mode)) {
                        return Some(RuntimeModeCeilingRefusal {
                            thread_id: event.thread_id.clone(),
                            runtime_mode: *rm,
                            refused: CeilingRefused::Turn,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    None
}

pub fn threads_starting_work(events: &[OrchestrationV2DomainEvent]) -> HashSet<String> {
    let mut created: HashSet<String> = HashSet::new();
    let mut starting: HashSet<String> = HashSet::new();
    for event in events {
        match event.event_type {
            OrchestrationV2DomainEventType::ThreadCreated => {
                created.insert(event.thread_id.clone());
            }
            OrchestrationV2DomainEventType::RunCreated
            | OrchestrationV2DomainEventType::RunAttemptCreated => {
                if !created.contains(&event.thread_id) {
                    starting.insert(event.thread_id.clone());
                }
            }
            _ => {}
        }
    }
    starting
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dispatch_modes(runtime: RuntimeMode, interaction: ProviderInteractionMode) -> DispatchModes {
        DispatchModes {
            runtime_mode: runtime,
            interaction_mode: interaction,
        }
    }

    #[test]
    fn exceeded_dispatch_mode_limit_runtime_above() {
        let limit = dispatch_modes(
            RuntimeMode::AutoAcceptEdits,
            ProviderInteractionMode::Default,
        );
        let modes = dispatch_modes(RuntimeMode::FullAccess, ProviderInteractionMode::Default);
        assert_eq!(
            exceeded_dispatch_mode_limit(&limit, &modes),
            Some(RefusalMode::Runtime)
        );
    }

    #[test]
    fn exceeded_dispatch_mode_limit_interaction_above() {
        let limit = dispatch_modes(RuntimeMode::FullAccess, ProviderInteractionMode::Plan);
        let modes = dispatch_modes(RuntimeMode::FullAccess, ProviderInteractionMode::Default);
        assert_eq!(
            exceeded_dispatch_mode_limit(&limit, &modes),
            Some(RefusalMode::Interaction)
        );
    }

    #[test]
    fn exceeded_dispatch_mode_limit_none() {
        let limit = dispatch_modes(RuntimeMode::FullAccess, ProviderInteractionMode::Default);
        let modes = dispatch_modes(RuntimeMode::ApprovalRequired, ProviderInteractionMode::Plan);
        assert_eq!(exceeded_dispatch_mode_limit(&limit, &modes), None);
    }

    #[test]
    fn narrow_to_ceiling_above() {
        let limit = Some(dispatch_modes(
            RuntimeMode::FullAccess,
            ProviderInteractionMode::Default,
        ));
        let ceiling = RuntimeModeCeiling {
            organization: "Example".to_string(),
            max_runtime_mode: RuntimeMode::AutoAcceptEdits,
        };
        let narrowed = narrow_to_ceiling(limit, Some(&ceiling)).unwrap();
        assert_eq!(narrowed.runtime_mode, RuntimeMode::AutoAcceptEdits);
        assert_eq!(narrowed.interaction_mode, ProviderInteractionMode::Default);
    }

    #[test]
    fn narrow_to_ceiling_below() {
        let limit = Some(dispatch_modes(
            RuntimeMode::ApprovalRequired,
            ProviderInteractionMode::Plan,
        ));
        let ceiling = RuntimeModeCeiling {
            organization: "Example".to_string(),
            max_runtime_mode: RuntimeMode::AutoAcceptEdits,
        };
        let narrowed = narrow_to_ceiling(limit.clone(), Some(&ceiling)).unwrap();
        assert_eq!(narrowed, limit.unwrap());
    }

    #[test]
    fn narrow_to_ceiling_none() {
        assert_eq!(narrow_to_ceiling(None, None), None);
        let limit = Some(dispatch_modes(
            RuntimeMode::FullAccess,
            ProviderInteractionMode::Default,
        ));
        assert_eq!(
            narrow_to_ceiling(limit.clone(), None).unwrap(),
            limit.unwrap()
        );
    }

    #[test]
    fn runtime_mode_ceiling_refusal_mode() {
        let max = RuntimeMode::AutoAcceptEdits;
        let events = vec![OrchestrationV2DomainEvent {
            event_type: OrchestrationV2DomainEventType::ThreadCreated,
            thread_id: "t1".to_string(),
            runtime_mode: Some(RuntimeMode::FullAccess),
        }];
        let modes = HashMap::new();
        let refusal = runtime_mode_ceiling_refusal(max, &events, &modes).unwrap();
        assert_eq!(refusal.thread_id, "t1");
        assert_eq!(refusal.refused, CeilingRefused::Mode);
    }

    #[test]
    fn runtime_mode_ceiling_refusal_turn() {
        let max = RuntimeMode::AutoAcceptEdits;
        let mut modes = HashMap::new();
        modes.insert("t1".to_string(), RuntimeMode::FullAccess);
        let events = vec![OrchestrationV2DomainEvent {
            event_type: OrchestrationV2DomainEventType::RunCreated,
            thread_id: "t1".to_string(),
            runtime_mode: None,
        }];
        let refusal = runtime_mode_ceiling_refusal(max, &events, &modes).unwrap();
        assert_eq!(refusal.refused, CeilingRefused::Turn);
    }

    #[test]
    fn runtime_mode_ceiling_refusal_none() {
        let max = RuntimeMode::FullAccess;
        let events = vec![OrchestrationV2DomainEvent {
            event_type: OrchestrationV2DomainEventType::ThreadCreated,
            thread_id: "t1".to_string(),
            runtime_mode: Some(RuntimeMode::ApprovalRequired),
        }];
        let modes = HashMap::new();
        assert_eq!(runtime_mode_ceiling_refusal(max, &events, &modes), None);
    }

    #[test]
    fn threads_starting_work_basic() {
        let events = vec![
            OrchestrationV2DomainEvent {
                event_type: OrchestrationV2DomainEventType::ThreadCreated,
                thread_id: "t1".to_string(),
                runtime_mode: None,
            },
            OrchestrationV2DomainEvent {
                event_type: OrchestrationV2DomainEventType::RunCreated,
                thread_id: "t2".to_string(),
                runtime_mode: None,
            },
            OrchestrationV2DomainEvent {
                event_type: OrchestrationV2DomainEventType::RunCreated,
                thread_id: "t1".to_string(),
                runtime_mode: None,
            },
        ];
        let starting = threads_starting_work(&events);
        assert!(starting.contains("t2"));
        assert!(!starting.contains("t1"));
    }

    #[test]
    fn threads_starting_work_empty() {
        assert!(threads_starting_work(&[]).is_empty());
    }

    #[test]
    fn is_runtime_mode_above_none_ceiling() {
        assert!(!is_runtime_mode_above(RuntimeMode::FullAccess, None));
    }

    #[test]
    fn is_runtime_mode_above_rank() {
        assert!(is_runtime_mode_above(
            RuntimeMode::FullAccess,
            Some(RuntimeMode::AutoAcceptEdits)
        ));
        assert!(!is_runtime_mode_above(
            RuntimeMode::ApprovalRequired,
            Some(RuntimeMode::FullAccess)
        ));
    }
}
