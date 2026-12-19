//! Port of `packages/shared/src/orchestrationV2ManualContinuation.ts`.

use std::collections::{HashMap, HashSet};

/// `OrchestrationV2Run` from `@ortres/contracts`: only `id` and `manualContinuationOfRunId` are
/// read here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationV2Run {
    pub id: String,
    pub manual_continuation_of_run_id: Option<String>,
}

/// `OrchestrationV2RunAttempt` from `@ortres/contracts`: only the fields the lookup reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationV2RunAttempt {
    pub id: String,
    pub run_id: String,
    pub attempt_ordinal: i64,
    pub reason: String,
}

/// `OrchestrationV2ProviderTurn` from `@ortres/contracts`: only the fields the delivery check
/// reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationV2ProviderTurn {
    pub run_attempt_id: Option<String>,
    /// `promptDropped?: true`; `Some(true)` means the turn was not delivered.
    pub prompt_dropped: Option<bool>,
}

/// `Pick<OrchestrationV2ThreadProjection, "runs" | "attempts" | "providerTurns">`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrchestrationV2ThreadProjection {
    pub runs: Vec<OrchestrationV2Run>,
    pub attempts: Vec<OrchestrationV2RunAttempt>,
    pub provider_turns: Vec<OrchestrationV2ProviderTurn>,
}

/// `isDeliveredProviderTurn` from `@ortres/contracts`: `turn.promptDropped !== true`.
fn is_delivered_provider_turn(turn: &OrchestrationV2ProviderTurn) -> bool {
    turn.prompt_dropped != Some(true)
}

/// `unsentManualContinuationSource`: the run whose message never reached the provider. A manual
/// continuation forwards its message to the source run it names; a source only still owes that
/// message while it has no accepted attempt and no later steering restart has superseded it.
pub fn unsent_manual_continuation_source<'a>(
    run: Option<&OrchestrationV2Run>,
    projection: &'a OrchestrationV2ThreadProjection,
) -> Option<&'a OrchestrationV2Run> {
    let mut source_id = run?.manual_continuation_of_run_id.clone()?;
    let runs: HashMap<&str, &OrchestrationV2Run> = projection
        .runs
        .iter()
        .map(|source| (source.id.as_str(), source))
        .collect();
    let accepted_attempts: HashSet<&str> = projection
        .provider_turns
        .iter()
        .filter(|turn| is_delivered_provider_turn(turn))
        .filter_map(|turn| turn.run_attempt_id.as_deref())
        .collect();
    let latest_attempt = |run_id: &str, matches: &dyn Fn(&OrchestrationV2RunAttempt) -> bool| {
        projection
            .attempts
            .iter()
            .filter(|attempt| attempt.run_id == run_id && matches(attempt))
            .map(|attempt| attempt.attempt_ordinal)
            .fold(0, i64::max)
    };
    let mut visited: HashSet<String> = HashSet::new();
    while !visited.contains(&source_id) {
        visited.insert(source_id.clone());
        let source = runs.get(source_id.as_str()).copied()?;
        let accepted = latest_attempt(&source_id, &|attempt| {
            accepted_attempts.contains(attempt.id.as_str())
        });
        // An accepted attempt delivered everything before it; only a later steering restart's
        // message is unsent.
        let restarted = latest_attempt(&source_id, &|attempt| attempt.reason == "steering_restart");
        if restarted > accepted {
            return Some(source);
        }
        if accepted > 0 {
            return None;
        }
        let Some(next_source_id) = source.manual_continuation_of_run_id.clone() else {
            return Some(source);
        };
        source_id = next_source_id;
    }
    None
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn run(id: &str, manual_continuation_of_run_id: Option<&str>) -> OrchestrationV2Run {
        OrchestrationV2Run {
            id: id.to_string(),
            manual_continuation_of_run_id: manual_continuation_of_run_id.map(str::to_string),
        }
    }

    fn attempt(id: &str, run_id: &str, ordinal: i64) -> OrchestrationV2RunAttempt {
        attempt_with_reason(id, run_id, ordinal, "initial")
    }

    fn attempt_with_reason(
        id: &str,
        run_id: &str,
        ordinal: i64,
        reason: &str,
    ) -> OrchestrationV2RunAttempt {
        OrchestrationV2RunAttempt {
            id: id.to_string(),
            run_id: run_id.to_string(),
            attempt_ordinal: ordinal,
            reason: reason.to_string(),
        }
    }

    fn turn(run_attempt_id: Option<&str>) -> OrchestrationV2ProviderTurn {
        OrchestrationV2ProviderTurn {
            run_attempt_id: run_attempt_id.map(str::to_string),
            prompt_dropped: None,
        }
    }

    fn projection(
        runs: Vec<OrchestrationV2Run>,
        attempts: Vec<OrchestrationV2RunAttempt>,
        provider_turns: Vec<OrchestrationV2ProviderTurn>,
    ) -> OrchestrationV2ThreadProjection {
        OrchestrationV2ThreadProjection {
            runs,
            attempts,
            provider_turns,
        }
    }

    #[test]
    fn returns_undefined_when_the_source_run_no_longer_exists() {
        assert_eq!(
            unsent_manual_continuation_source(
                Some(&run("r2", Some("ghost"))),
                &projection(vec![run("r2", None)], vec![], vec![]),
            ),
            None
        );
    }

    #[test]
    fn returns_the_source_run_when_it_never_had_an_accepted_attempt() {
        let source = run("src", None);
        assert_eq!(
            unsent_manual_continuation_source(
                Some(&run("r2", Some("src"))),
                &projection(vec![source.clone()], vec![], vec![]),
            ),
            Some(&source)
        );
    }

    #[test]
    fn returns_undefined_once_the_source_attempt_was_accepted() {
        let a1 = attempt("a1", "src", 1);
        assert_eq!(
            unsent_manual_continuation_source(
                Some(&run("r2", Some("src"))),
                &projection(vec![run("src", None)], vec![a1], vec![turn(Some("a1"))]),
            ),
            None
        );
    }

    #[test]
    fn returns_the_source_when_a_steering_restart_ran_after_the_accepted_attempt() {
        let source = run("src", None);
        let a1 = attempt("a1", "src", 1);
        let a2 = attempt_with_reason("a2", "src", 2, "steering_restart");
        assert_eq!(
            unsent_manual_continuation_source(
                Some(&run("r2", Some("src"))),
                &projection(vec![source.clone()], vec![a1, a2], vec![turn(Some("a1"))]),
            ),
            Some(&source)
        );
    }

    #[test]
    fn ignores_a_steering_restart_that_predates_the_accepted_attempt() {
        let a1 = attempt_with_reason("a1", "src", 1, "steering_restart");
        let a2 = attempt("a2", "src", 2);
        assert_eq!(
            unsent_manual_continuation_source(
                Some(&run("r2", Some("src"))),
                &projection(vec![run("src", None)], vec![a1, a2], vec![turn(Some("a2"))]),
            ),
            None
        );
    }

    #[test]
    fn walks_a_chain_of_manual_continuations_until_a_source_that_never_delivered() {
        let root = run("root", None);
        let mid = run("mid", Some("root"));
        assert_eq!(
            unsent_manual_continuation_source(
                Some(&run("r3", Some("mid"))),
                &projection(vec![root.clone(), mid], vec![], vec![]),
            ),
            Some(&root)
        );
    }

    #[test]
    fn stops_the_chain_at_a_source_whose_attempt_was_accepted() {
        let root = run("root", None);
        let mid = run("mid", Some("root"));
        let mid_accepted = attempt("a-mid", "mid", 1);
        let root_restart = attempt_with_reason("a-root", "root", 1, "steering_restart");
        // mid's accepted attempt already delivered the forwarded message, so
        // root's older steering restart is not still pending.
        assert_eq!(
            unsent_manual_continuation_source(
                Some(&run("r3", Some("mid"))),
                &projection(
                    vec![root, mid],
                    vec![mid_accepted, root_restart],
                    vec![turn(Some("a-mid"))],
                ),
            ),
            None
        );
    }

    #[test]
    fn stops_on_a_cyclic_continuation_chain_instead_of_looping() {
        let a = run("a", Some("b"));
        let b = run("b", Some("a"));
        assert_eq!(
            unsent_manual_continuation_source(
                Some(&run("c", Some("a"))),
                &projection(vec![a, b], vec![], vec![]),
            ),
            None
        );
    }

    #[test]
    fn treats_a_turn_with_prompt_dropped_as_unsent() {
        let source = run("src", None);
        let a1 = attempt("a1", "src", 1);
        let dropped = OrchestrationV2ProviderTurn {
            prompt_dropped: Some(true),
            ..turn(Some("a1"))
        };
        assert_eq!(
            unsent_manual_continuation_source(
                Some(&run("r2", Some("src"))),
                &projection(vec![source.clone()], vec![a1], vec![dropped]),
            ),
            Some(&source)
        );
    }

    // ---- branch tests ----

    #[test]
    fn returns_undefined_without_a_run_or_a_manual_continuation_link() {
        let projection = projection(vec![], vec![], vec![]);
        assert_eq!(unsent_manual_continuation_source(None, &projection), None);
        assert_eq!(
            unsent_manual_continuation_source(Some(&run("r2", None)), &projection),
            None
        );
    }

    #[test]
    fn a_turn_with_prompt_dropped_false_is_delivered() {
        let source = run("src", None);
        let a1 = attempt("a1", "src", 1);
        let delivered = OrchestrationV2ProviderTurn {
            prompt_dropped: Some(false),
            ..turn(Some("a1"))
        };
        assert_eq!(
            unsent_manual_continuation_source(
                Some(&run("r2", Some("src"))),
                &projection(vec![source], vec![a1], vec![delivered]),
            ),
            None
        );
    }

    #[test]
    fn ignores_attempts_and_turns_of_other_runs_and_null_attempt_ids() {
        let source = run("src", None);
        let other_run_attempt = attempt("a-other", "other", 5);
        assert_eq!(
            unsent_manual_continuation_source(
                Some(&run("r2", Some("src"))),
                &projection(
                    vec![source.clone(), run("other", None)],
                    vec![other_run_attempt],
                    vec![turn(None), turn(Some("a-other"))],
                ),
            ),
            Some(&source)
        );
    }

    #[test]
    fn returns_the_first_source_whose_manual_continuation_is_unset_in_a_chain() {
        let root = run("root", None);
        let mid = run("mid", Some("root"));
        let top = run("top", Some("mid"));
        assert_eq!(
            unsent_manual_continuation_source(
                Some(&top),
                &projection(vec![mid, root.clone(), top.clone()], vec![], vec![]),
            ),
            Some(&root)
        );
    }
}
