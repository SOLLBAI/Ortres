//! Dispatch mode limits and the runtime-mode ceiling, ported from
//! `apps/server/src/orchestration-v2/DispatchModeLimit.ts`.
//!
//! `RuntimeMode`, `ProviderInteractionMode` and `isRuntimeModeAbove` come from
//! `packages/contracts/src/providerPolicy.ts`, which has no shared generated type in
//! `ortres-types` yet, so they are defined here from that file's literals and ranks.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// The `DispatchModeLimit` context reference key.
pub const DISPATCH_MODE_LIMIT: &str = "t3/orchestration-v2/DispatchModeLimit";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RuntimeMode {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl RuntimeMode {
    /// `None` for a literal that this version does not know.
    pub fn parse(literal: &str) -> Option<Self> {
        let mut modes = [
            Self::ApprovalRequired,
            Self::AutoAcceptEdits,
            Self::Auto,
            Self::FullAccess,
        ]
        .into_iter();
        modes.find(|mode| mode.as_str() == literal)
    }

    /// The contract literal (`packages/contracts/src/providerPolicy.ts`).
    pub fn as_str(self) -> &'static str {
        match self {
            RuntimeMode::ApprovalRequired => "approval-required",
            RuntimeMode::AutoAcceptEdits => "auto-accept-edits",
            RuntimeMode::Auto => "auto",
            RuntimeMode::FullAccess => "full-access",
        }
    }

    fn rank(self) -> u32 {
        match self {
            RuntimeMode::ApprovalRequired => 0,
            RuntimeMode::AutoAcceptEdits => 1,
            RuntimeMode::Auto => 2,
            RuntimeMode::FullAccess => 3,
        }
    }
}

/// `isRuntimeModeAbove`: whether `mode` grants more than `ceiling`; no ceiling allows every mode.
pub fn is_runtime_mode_above(mode: RuntimeMode, ceiling: Option<RuntimeMode>) -> bool {
    ceiling.is_some_and(|ceiling| mode.rank() > ceiling.rank())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProviderInteractionMode {
    Plan,
    Default,
}

impl ProviderInteractionMode {
    /// `None` for a literal that this version does not know.
    pub fn parse(literal: &str) -> Option<Self> {
        let mut modes = [Self::Plan, Self::Default].into_iter();
        modes.find(|mode| mode.as_str() == literal)
    }

    /// The contract literal (`packages/contracts/src/providerPolicy.ts`).
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderInteractionMode::Plan => "plan",
            ProviderInteractionMode::Default => "default",
        }
    }
}

fn interaction_mode_rank(mode: ProviderInteractionMode) -> u32 {
    match mode {
        ProviderInteractionMode::Plan => 0,
        ProviderInteractionMode::Default => 1,
    }
}

/// `DispatchModes`: the mode pair a limit or a thread carries.
pub trait DispatchModes: Clone {
    fn runtime_mode(&self) -> RuntimeMode;
    fn interaction_mode(&self) -> ProviderInteractionMode;
    fn with_runtime_mode(self, runtime_mode: RuntimeMode) -> Self;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchModesImpl {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
}

impl DispatchModes for DispatchModesImpl {
    fn runtime_mode(&self) -> RuntimeMode {
        self.runtime_mode
    }

    fn interaction_mode(&self) -> ProviderInteractionMode {
        self.interaction_mode
    }

    fn with_runtime_mode(mut self, runtime_mode: RuntimeMode) -> Self {
        self.runtime_mode = runtime_mode;
        self
    }
}

/// Which side of a `DispatchModes` pair exceeded a limit: `"runtime"` or `"interaction"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExceededMode {
    Runtime,
    Interaction,
}

impl ExceededMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ExceededMode::Runtime => "runtime",
            ExceededMode::Interaction => "interaction",
        }
    }
}

/// `exceededDispatchModeLimit`.
pub fn exceeded_dispatch_mode_limit(
    limit: &impl DispatchModes,
    modes: &impl DispatchModes,
) -> Option<ExceededMode> {
    if is_runtime_mode_above(modes.runtime_mode(), Some(limit.runtime_mode())) {
        Some(ExceededMode::Runtime)
    } else if interaction_mode_rank(modes.interaction_mode())
        > interaction_mode_rank(limit.interaction_mode())
    {
        Some(ExceededMode::Interaction)
    } else {
        None
    }
}

/// `DispatchModeRefusal`: a command refused because a thread sits above the caller's limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchModeRefusal {
    pub thread_id: String,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
    pub mode: ExceededMode,
}

impl DispatchModes for DispatchModeRefusal {
    fn runtime_mode(&self) -> RuntimeMode {
        self.runtime_mode
    }

    fn interaction_mode(&self) -> ProviderInteractionMode {
        self.interaction_mode
    }

    fn with_runtime_mode(mut self, runtime_mode: RuntimeMode) -> Self {
        self.runtime_mode = runtime_mode;
        self
    }
}

/// `DispatchModeLimitValue`: a caller limit plus the refusal slot the command lock rechecks.
#[derive(Debug, Clone)]
pub struct DispatchModeLimitValue {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
    pub refused: Option<Arc<Mutex<Option<DispatchModeRefusal>>>>,
}

impl DispatchModes for DispatchModeLimitValue {
    fn runtime_mode(&self) -> RuntimeMode {
        self.runtime_mode
    }

    fn interaction_mode(&self) -> ProviderInteractionMode {
        self.interaction_mode
    }

    fn with_runtime_mode(mut self, runtime_mode: RuntimeMode) -> Self {
        self.runtime_mode = runtime_mode;
        self
    }
}

/// The administrator's `limits.maxRuntimeMode`, which applies to every caller, the user included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeModeCeiling {
    pub organization: String,
    pub max_runtime_mode: RuntimeMode,
}

/// `narrowToCeiling`: a caller's limit, lowered to the ceiling when above it.
pub fn narrow_to_ceiling<Limit: DispatchModes>(
    limit: Option<&Limit>,
    ceiling: Option<&RuntimeModeCeiling>,
) -> Option<Limit> {
    let limit = limit?;
    let ceiling = match ceiling {
        Some(ceiling) => ceiling,
        None => return Some(limit.clone()),
    };
    if is_runtime_mode_above(limit.runtime_mode(), Some(ceiling.max_runtime_mode)) {
        Some(limit.clone().with_runtime_mode(ceiling.max_runtime_mode))
    } else {
        Some(limit.clone())
    }
}

/// What a ceiling refusal was about: `"mode"` (created in or switched to the mode) or
/// `"turn"` (a turn would run in it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CeilingRefusalKind {
    Mode,
    Turn,
}

impl CeilingRefusalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CeilingRefusalKind::Mode => "mode",
            CeilingRefusalKind::Turn => "turn",
        }
    }
}

/// `RuntimeModeCeilingRefusal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeModeCeilingRefusal {
    pub thread_id: String,
    pub runtime_mode: RuntimeMode,
    pub refused: CeilingRefusalKind,
}

/// The parts of an `OrchestrationV2DomainEvent` the ceiling and starting-work reads judge:
/// `thread.created` / `thread.runtime-mode-updated` carry their payload's runtime mode,
/// `run.created` / `run-attempt.created` start work on their thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrchestrationV2DomainEvent<'a> {
    ThreadCreated {
        thread_id: &'a str,
        runtime_mode: RuntimeMode,
    },
    ThreadRuntimeModeUpdated {
        thread_id: &'a str,
        runtime_mode: RuntimeMode,
    },
    RunCreated {
        thread_id: &'a str,
    },
    RunAttemptCreated {
        thread_id: &'a str,
    },
    Other,
}

impl OrchestrationV2DomainEvent<'_> {
    fn thread_id(&self) -> Option<&str> {
        match self {
            OrchestrationV2DomainEvent::ThreadCreated { thread_id, .. }
            | OrchestrationV2DomainEvent::ThreadRuntimeModeUpdated { thread_id, .. }
            | OrchestrationV2DomainEvent::RunCreated { thread_id }
            | OrchestrationV2DomainEvent::RunAttemptCreated { thread_id } => Some(thread_id),
            OrchestrationV2DomainEvent::Other => None,
        }
    }
}

/// `runtimeModeCeilingRefusal`: what a planned command would do above the ceiling, judged by
/// its events. Lowering a mode, and commands that start no work, stay open above the ceiling.
pub fn runtime_mode_ceiling_refusal(
    max_runtime_mode: RuntimeMode,
    events: &[OrchestrationV2DomainEvent<'_>],
    runtime_modes: &HashMap<String, RuntimeMode>,
) -> Option<RuntimeModeCeilingRefusal> {
    let mut planned = runtime_modes.clone();
    for event in events {
        match event {
            OrchestrationV2DomainEvent::ThreadCreated { runtime_mode, .. }
            | OrchestrationV2DomainEvent::ThreadRuntimeModeUpdated { runtime_mode, .. } => {
                let thread_id = event.thread_id()?;
                planned.insert(thread_id.to_string(), *runtime_mode);
                if is_runtime_mode_above(*runtime_mode, Some(max_runtime_mode)) {
                    return Some(RuntimeModeCeilingRefusal {
                        thread_id: thread_id.to_string(),
                        runtime_mode: *runtime_mode,
                        refused: CeilingRefusalKind::Mode,
                    });
                }
            }
            OrchestrationV2DomainEvent::RunCreated { .. }
            | OrchestrationV2DomainEvent::RunAttemptCreated { .. } => {
                let thread_id = event.thread_id()?;
                if let Some(runtime_mode) = planned.get(thread_id)
                    && is_runtime_mode_above(*runtime_mode, Some(max_runtime_mode))
                {
                    return Some(RuntimeModeCeilingRefusal {
                        thread_id: thread_id.to_string(),
                        runtime_mode: *runtime_mode,
                        refused: CeilingRefusalKind::Turn,
                    });
                }
            }
            OrchestrationV2DomainEvent::Other => {}
        }
    }
    None
}

/// `threadsStartingWork`: threads whose committed mode the ceiling refusal needs.
pub fn threads_starting_work(events: &[OrchestrationV2DomainEvent<'_>]) -> HashSet<String> {
    let mut created: HashSet<&str> = HashSet::new();
    let mut starting: HashSet<String> = HashSet::new();
    for event in events {
        match event {
            OrchestrationV2DomainEvent::ThreadCreated { thread_id, .. } => {
                created.insert(thread_id);
            }
            OrchestrationV2DomainEvent::RunCreated { thread_id }
            | OrchestrationV2DomainEvent::RunAttemptCreated { thread_id }
                if !created.contains(thread_id) =>
            {
                starting.insert(thread_id.to_string());
            }
            _ => {}
        }
    }
    starting
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn modes(runtime_mode: RuntimeMode) -> DispatchModesImpl {
        DispatchModesImpl {
            runtime_mode,
            interaction_mode: ProviderInteractionMode::Default,
        }
    }

    fn supervised_limit() -> DispatchModesImpl {
        DispatchModesImpl {
            runtime_mode: RuntimeMode::ApprovalRequired,
            interaction_mode: ProviderInteractionMode::Default,
        }
    }

    fn ceiling() -> RuntimeModeCeiling {
        RuntimeModeCeiling {
            organization: "Example Corp".to_string(),
            max_runtime_mode: RuntimeMode::AutoAcceptEdits,
        }
    }

    // TS case 1: a raised thread is refused under the limit until lowered.
    #[test]
    fn raised_thread_exceeds_the_limit_until_lowered() {
        let limit = supervised_limit();
        assert_eq!(
            exceeded_dispatch_mode_limit(&limit, &modes(RuntimeMode::FullAccess)),
            Some(ExceededMode::Runtime)
        );
        assert_eq!(
            exceeded_dispatch_mode_limit(&limit, &modes(RuntimeMode::ApprovalRequired)),
            None
        );
        assert_eq!(
            exceeded_dispatch_mode_limit(
                &limit,
                &DispatchModesImpl {
                    runtime_mode: RuntimeMode::ApprovalRequired,
                    interaction_mode: ProviderInteractionMode::Plan,
                }
            ),
            None
        );
        let plan_limit = DispatchModesImpl {
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: ProviderInteractionMode::Plan,
        };
        assert_eq!(
            exceeded_dispatch_mode_limit(&plan_limit, &modes(RuntimeMode::FullAccess)),
            Some(ExceededMode::Interaction)
        );
    }

    // TS case 2: forking a raised source thread exceeds the limit on the source modes.
    #[test]
    fn fork_of_a_raised_source_exceeds_the_limit() {
        let limit = supervised_limit();
        assert_eq!(
            exceeded_dispatch_mode_limit(&limit, &modes(RuntimeMode::FullAccess)),
            Some(ExceededMode::Runtime)
        );
        assert_eq!(
            exceeded_dispatch_mode_limit(&limit, &modes(RuntimeMode::ApprovalRequired)),
            None
        );
    }

    // TS case 3: creating or switching a thread above the ceiling is a mode refusal.
    #[test]
    fn ceiling_refuses_modes_above_it() {
        let ceiling = ceiling();
        let mut committed = HashMap::new();
        assert_eq!(
            runtime_mode_ceiling_refusal(
                ceiling.max_runtime_mode,
                &[OrchestrationV2DomainEvent::ThreadCreated {
                    thread_id: "thread:ceiling-user",
                    runtime_mode: RuntimeMode::FullAccess,
                }],
                &committed,
            ),
            Some(RuntimeModeCeilingRefusal {
                thread_id: "thread:ceiling-user".to_string(),
                runtime_mode: RuntimeMode::FullAccess,
                refused: CeilingRefusalKind::Mode,
            })
        );
        committed.insert(
            "thread:ceiling-user".to_string(),
            RuntimeMode::ApprovalRequired,
        );
        assert_eq!(
            runtime_mode_ceiling_refusal(
                ceiling.max_runtime_mode,
                &[OrchestrationV2DomainEvent::ThreadRuntimeModeUpdated {
                    thread_id: "thread:ceiling-user",
                    runtime_mode: RuntimeMode::Auto,
                }],
                &committed,
            )
            .map(|refusal| refusal.refused),
            Some(CeilingRefusalKind::Mode)
        );
        assert_eq!(
            runtime_mode_ceiling_refusal(
                ceiling.max_runtime_mode,
                &[OrchestrationV2DomainEvent::ThreadRuntimeModeUpdated {
                    thread_id: "thread:ceiling-user",
                    runtime_mode: RuntimeMode::AutoAcceptEdits,
                }],
                &committed,
            ),
            None
        );
    }

    // TS case 4: narrowToCeiling lowers an above-ceiling caller limit inside the lock.
    #[test]
    fn narrow_to_ceiling_lowers_only_above_ceiling_limits() {
        let ceiling = ceiling();
        let caller = modes(RuntimeMode::FullAccess);
        assert_eq!(
            narrow_to_ceiling(Some(&caller), Some(&ceiling)).map(|narrowed| narrowed.runtime_mode),
            Some(RuntimeMode::AutoAcceptEdits)
        );
        let at_ceiling = modes(RuntimeMode::AutoAcceptEdits);
        assert_eq!(
            narrow_to_ceiling(Some(&at_ceiling), Some(&ceiling)),
            Some(at_ceiling.clone())
        );
        assert_eq!(
            narrow_to_ceiling::<DispatchModesImpl>(None, Some(&ceiling)),
            None
        );
        assert_eq!(narrow_to_ceiling(Some(&caller), None), Some(caller.clone()));
        assert!(is_runtime_mode_above(
            RuntimeMode::FullAccess,
            Some(RuntimeMode::AutoAcceptEdits)
        ));
        assert!(!is_runtime_mode_above(RuntimeMode::FullAccess, None));
    }

    // TS case 5: turns on a thread above the ceiling are refused until lowered.
    #[test]
    fn ceiling_refuses_turns_until_the_mode_is_lowered() {
        let ceiling = ceiling();
        let committed =
            HashMap::from([("thread:ceiling-raised".to_string(), RuntimeMode::FullAccess)]);
        assert_eq!(
            runtime_mode_ceiling_refusal(
                ceiling.max_runtime_mode,
                &[OrchestrationV2DomainEvent::RunCreated {
                    thread_id: "thread:ceiling-raised",
                }],
                &committed,
            ),
            Some(RuntimeModeCeilingRefusal {
                thread_id: "thread:ceiling-raised".to_string(),
                runtime_mode: RuntimeMode::FullAccess,
                refused: CeilingRefusalKind::Turn,
            })
        );
        // Lowering the mode in the same plan drops the planned mode under the ceiling.
        assert_eq!(
            runtime_mode_ceiling_refusal(
                ceiling.max_runtime_mode,
                &[
                    OrchestrationV2DomainEvent::ThreadRuntimeModeUpdated {
                        thread_id: "thread:ceiling-raised",
                        runtime_mode: RuntimeMode::ApprovalRequired,
                    },
                    OrchestrationV2DomainEvent::RunCreated {
                        thread_id: "thread:ceiling-raised",
                    },
                ],
                &committed,
            ),
            None
        );
        // Housekeeping (no run, no mode change) on the raised thread stays open.
        assert_eq!(
            runtime_mode_ceiling_refusal(
                ceiling.max_runtime_mode,
                &[OrchestrationV2DomainEvent::Other],
                &committed,
            ),
            None
        );
    }

    // TS case 6: a queued run above the ceiling is judged by the mode lowered before it starts.
    #[test]
    fn threads_starting_work_skips_threads_the_plan_creates() {
        let events = [
            OrchestrationV2DomainEvent::ThreadCreated {
                thread_id: "thread:ceiling-queue",
                runtime_mode: RuntimeMode::ApprovalRequired,
            },
            OrchestrationV2DomainEvent::RunCreated {
                thread_id: "thread:ceiling-queue",
            },
            OrchestrationV2DomainEvent::RunAttemptCreated {
                thread_id: "thread:committed-before",
            },
        ];
        assert_eq!(
            threads_starting_work(&events),
            HashSet::from(["thread:committed-before".to_string()])
        );
        assert_eq!(threads_starting_work(&[]), HashSet::new());
    }
}
