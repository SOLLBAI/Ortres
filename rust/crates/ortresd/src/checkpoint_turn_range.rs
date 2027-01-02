#![allow(dead_code)]
use crate::checkpoint_context::CheckpointContext;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const CHECKPOINT_REFS_PREFIX: &str = "refs/t3/orchestration-v2/checkpoints";

fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i];
        let b1 = if i + 1 < input.len() { input[i + 1] } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] } else { 0 };
        let triple = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        }
        if i + 2 < input.len() {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        }
        i += 3;
    }
    out
}

/// `scopeRef` of `CheckpointService.ts`.
pub fn scope_ref(scope_id: &str, name: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(scope_id.as_bytes());
    let digest = hasher.finalize();
    let hex = format!("{digest:x}");
    let scope_key = hex[..32].to_owned();
    let b64 = base64url_encode(scope_key.as_bytes());
    format!("{CHECKPOINT_REFS_PREFIX}/{b64}/{name}")
}

pub fn checkpoint_ref_for_scope_ordinal(scope_id: &str, ordinal_within_scope: i64) -> String {
    scope_ref(scope_id, &format!("ordinal/{ordinal_within_scope}"))
}

/// The checkout a turn started from when the folder changed between turns.
pub fn turn_start_ref(checkpoint_ref: &str) -> String {
    format!("{checkpoint_ref}-start")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnRangeError {
    ThreadNotFound,
    TurnRangeUnavailable {
        requested_turn_count: i64,
        available_turn_count: i64,
    },
    RefUnavailable {
        turn_count: i64,
        checkpoint: &'static str,
    },
    WorkspacePathMissing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnPlan {
    pub to_scope_id: String,
    pub to_scope_cwd: String,
    pub to_checkpoint_ref: String,
    pub from_checkpoint_ref: Option<String>,
    pub nested_scopes: Option<Vec<(String, String)>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnRange {
    Empty,
    Plan(TurnPlan),
}

pub fn select_turn_range(
    context: &CheckpointContext,
    from_turn_count: i64,
    to_turn_count: i64,
) -> Result<TurnRange, TurnRangeError> {
    if from_turn_count == to_turn_count {
        return Ok(TurnRange::Empty);
    }

    let completed_ids: Vec<String> = context
        .runs
        .iter()
        .filter(|r| r.status == "completed")
        .map(|r| r.id.clone())
        .collect();

    let has_repositories = context
        .checkpoint_scopes
        .iter()
        .any(|s| s.repository_path.is_some());

    // turn = checkpoints in context order with ready or missing, app_run_ordinal Some, run_id Some and in completed
    let turn: Vec<&crate::checkpoint_context::ContextCheckpoint> = context
        .checkpoints
        .iter()
        .filter(|ck| {
            (ck.status == "ready" || ck.status == "missing")
                && ck.app_run_ordinal.is_some()
                && ck.run_id.is_some()
                && completed_ids.contains(&ck.run_id.clone().unwrap_or_default())
        })
        .collect();

    let ready: Vec<&crate::checkpoint_context::ContextCheckpoint> = turn
        .iter()
        .filter(|ck| ck.status == "ready")
        .copied()
        .collect();

    let max = turn
        .iter()
        .filter_map(|ck| ck.app_run_ordinal)
        .max()
        .unwrap_or(0);

    if to_turn_count > max {
        return Err(TurnRangeError::TurnRangeUnavailable {
            requested_turn_count: to_turn_count,
            available_turn_count: max,
        });
    }

    let to_ck = match turn
        .iter()
        .find(|ck| ck.app_run_ordinal == Some(to_turn_count))
    {
        Some(c) => *c,
        None => {
            return Err(TurnRangeError::RefUnavailable {
                turn_count: to_turn_count,
                checkpoint: "to",
            });
        }
    };

    let to_scope = match context
        .checkpoint_scopes
        .iter()
        .find(|s| s.id == to_ck.scope_id)
    {
        Some(s) => s,
        None => return Err(TurnRangeError::WorkspacePathMissing),
    };

    let nested_scopes = if has_repositories {
        let mut scopes = Vec::new();
        scopes.push((to_scope.id.clone(), to_scope.cwd.clone()));
        for scope in &context.checkpoint_scopes {
            if scope.repository_path.is_none() {
                continue;
            }
            if scope.id == to_scope.id {
                continue;
            }
            // Has at least one checkpoint (any status) with that scope_id and ordinal_within_scope <= to
            let has = context
                .checkpoints
                .iter()
                .any(|ck| ck.scope_id == scope.id && ck.ordinal_within_scope <= to_turn_count);
            if has {
                scopes.push((scope.id.clone(), scope.cwd.clone()));
            }
        }
        Some(scopes)
    } else {
        None
    };

    if to_ck.status == "missing" {
        return Ok(TurnRange::Plan(TurnPlan {
            to_scope_id: to_scope.id.clone(),
            to_scope_cwd: to_scope.cwd.clone(),
            to_checkpoint_ref: to_ck.checkpoint_ref.clone(),
            from_checkpoint_ref: None,
            nested_scopes,
        }));
    }

    let parent = if from_turn_count == to_turn_count - 1 {
        context.checkpoints.iter().find(|ck| {
            ck.status == "ready"
                && ck.scope_id == to_ck.scope_id
                && ck.ordinal_within_scope == to_ck.ordinal_within_scope - 1
        })
    } else {
        None
    };

    let from_ref = if from_turn_count == 0 {
        let root_scope = context
            .checkpoint_scopes
            .iter()
            .find(|s| s.kind == "root_run");
        root_scope.map(|rs| {
            let recorded = |ordinal: i64, status: &str| {
                context.checkpoints.iter().find(|ck| {
                    ck.scope_id == rs.id
                        && ck.status == status
                        && ck.ordinal_within_scope <= ordinal
                })
            };
            // A first turn that never started leaves turn 0 missing: start at the next checkpoint.
            recorded(0, "missing")
                .and_then(|_| recorded(to_ck.ordinal_within_scope - 1, "ready"))
                .map_or_else(
                    || checkpoint_ref_for_scope_ordinal(&rs.id, 0),
                    |ck| ck.checkpoint_ref.clone(),
                )
        })
    } else if let Some(p) = parent {
        Some(p.checkpoint_ref.clone())
    } else {
        ready
            .iter()
            .find(|ck| ck.app_run_ordinal == Some(from_turn_count))
            .map(|ck| ck.checkpoint_ref.clone())
    };

    let from_ref = match from_ref {
        Some(r) => r,
        None => {
            return Err(TurnRangeError::RefUnavailable {
                turn_count: from_turn_count,
                checkpoint: "from",
            });
        }
    };

    Ok(TurnRange::Plan(TurnPlan {
        to_scope_id: to_scope.id.clone(),
        to_scope_cwd: to_scope.cwd.clone(),
        to_checkpoint_ref: to_ck.checkpoint_ref.clone(),
        from_checkpoint_ref: Some(from_ref),
        nested_scopes,
    }))
}

pub fn error_json(error: &TurnRangeError, thread_id: &str, full_thread: bool) -> Value {
    let (tag, message) = if full_thread {
        (
            "OrchestrationGetFullThreadDiffError",
            "Failed to load full thread diff",
        )
    } else {
        ("OrchestrationGetTurnDiffError", "Failed to load turn diff")
    };
    let (name, c_message) = match error {
        TurnRangeError::ThreadNotFound => (
            "CheckpointThreadNotFoundError",
            format!(
                "Checkpoint invariant violation in CheckpointDiffQuery.getTurnDiff: Thread '{thread_id}' not found."
            ),
        ),
        TurnRangeError::TurnRangeUnavailable {
            requested_turn_count,
            available_turn_count,
        } => (
            "CheckpointTurnRangeUnavailableError",
            format!(
                "Checkpoint unavailable for thread {thread_id} turn {requested_turn_count}: Turn diff range exceeds current turn count: requested {requested_turn_count}, current {available_turn_count}."
            ),
        ),
        TurnRangeError::RefUnavailable {
            turn_count,
            checkpoint: _,
        } => (
            "CheckpointRefUnavailableError",
            format!(
                "Checkpoint unavailable for thread {thread_id} turn {turn_count}: Checkpoint ref is unavailable for turn {turn_count}."
            ),
        ),
        TurnRangeError::WorkspacePathMissing => (
            "CheckpointWorkspacePathMissingError",
            format!(
                "Checkpoint invariant violation in CheckpointDiffQuery.getTurnDiff: Workspace path missing for thread '{thread_id}' when computing turn diff."
            ),
        ),
    };
    let mut cause_map = serde_json::Map::new();
    cause_map.insert("name".to_owned(), Value::String(name.to_owned()));
    cause_map.insert("message".to_owned(), Value::String(c_message));
    let mut root = serde_json::Map::new();
    root.insert("_tag".to_owned(), Value::String(tag.to_owned()));
    root.insert("message".to_owned(), Value::String(message.to_owned()));
    root.insert("cause".to_owned(), Value::Object(cause_map));
    Value::Object(root)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::checkpoint_context::{
        CheckpointContext, ContextCheckpoint, ContextRun, ContextScope,
    };

    fn base_context() -> CheckpointContext {
        let runs = vec![
            ContextRun {
                id: "r1".to_owned(),
                ordinal: 1,
                status: "completed".to_owned(),
            },
            ContextRun {
                id: "r2".to_owned(),
                ordinal: 2,
                status: "completed".to_owned(),
            },
            ContextRun {
                id: "r3".to_owned(),
                ordinal: 3,
                status: "interrupted".to_owned(),
            },
            ContextRun {
                id: "r4".to_owned(),
                ordinal: 4,
                status: "completed".to_owned(),
            },
            ContextRun {
                id: "r5".to_owned(),
                ordinal: 5,
                status: "completed".to_owned(),
            },
        ];
        let scopes = vec![
            ContextScope {
                id: "s-root".to_owned(),
                run_id: Some("r1".to_owned()),
                kind: "root_run".to_owned(),
                cwd: "/w/app".to_owned(),
                label: None,
                repository_path: None,
            },
            ContextScope {
                id: "s-api".to_owned(),
                run_id: None,
                kind: "manual".to_owned(),
                cwd: "/w/app/api".to_owned(),
                label: Some("api".to_owned()),
                repository_path: Some("/w/app/api".to_owned()),
            },
        ];
        let checkpoints = vec![
            ContextCheckpoint {
                scope_id: "s-api".to_owned(),
                run_id: None,
                ordinal_within_scope: 0,
                app_run_ordinal: None,
                status: "ready".to_owned(),
                checkpoint_ref: "refB0".to_owned(),
            },
            ContextCheckpoint {
                scope_id: "s-api".to_owned(),
                run_id: Some("r2".to_owned()),
                ordinal_within_scope: 2,
                app_run_ordinal: None,
                status: "ready".to_owned(),
                checkpoint_ref: "refB2".to_owned(),
            },
            ContextCheckpoint {
                scope_id: "s-root".to_owned(),
                run_id: None,
                ordinal_within_scope: 0,
                app_run_ordinal: None,
                status: "ready".to_owned(),
                checkpoint_ref: "refA0".to_owned(),
            },
            ContextCheckpoint {
                scope_id: "s-root".to_owned(),
                run_id: Some("r1".to_owned()),
                ordinal_within_scope: 1,
                app_run_ordinal: Some(1),
                status: "ready".to_owned(),
                checkpoint_ref: "refA1".to_owned(),
            },
            ContextCheckpoint {
                scope_id: "s-root".to_owned(),
                run_id: Some("r2".to_owned()),
                ordinal_within_scope: 2,
                app_run_ordinal: Some(2),
                status: "ready".to_owned(),
                checkpoint_ref: "refA2".to_owned(),
            },
            ContextCheckpoint {
                scope_id: "s-root".to_owned(),
                run_id: Some("r3".to_owned()),
                ordinal_within_scope: 3,
                app_run_ordinal: Some(3),
                status: "ready".to_owned(),
                checkpoint_ref: "refA3".to_owned(),
            },
            ContextCheckpoint {
                scope_id: "s-root".to_owned(),
                run_id: Some("r4".to_owned()),
                ordinal_within_scope: 4,
                app_run_ordinal: Some(4),
                status: "missing".to_owned(),
                checkpoint_ref: "refA4".to_owned(),
            },
            ContextCheckpoint {
                scope_id: "s-root".to_owned(),
                run_id: Some("r5".to_owned()),
                ordinal_within_scope: 5,
                app_run_ordinal: Some(5),
                status: "ready".to_owned(),
                checkpoint_ref: "refA5".to_owned(),
            },
        ];
        CheckpointContext {
            runs,
            checkpoint_scopes: scopes,
            checkpoints,
        }
    }

    fn after_stopped_run(stopped_run_captured: bool) -> CheckpointContext {
        let mut ctx = base_context();
        ctx.runs.truncate(3);
        ctx.runs[1].status = "interrupted".to_owned();
        ctx.runs[2].status = "completed".to_owned();
        ctx.checkpoint_scopes.truncate(1);
        ctx.checkpoints
            .retain(|c| c.scope_id == "s-root" && c.ordinal_within_scope <= 3);
        if !stopped_run_captured {
            ctx.checkpoints[2].run_id = None;
            ctx.checkpoints[2].app_run_ordinal = None;
        }
        ctx
    }

    #[test]
    fn diffs_the_turn_after_a_stopped_run_from_its_parent_checkpoint() {
        for stopped_run_captured in [false, true] {
            let ctx = after_stopped_run(stopped_run_captured);
            let refs = |from| match select_turn_range(&ctx, from, 3) {
                Ok(TurnRange::Plan(plan)) => (plan.from_checkpoint_ref, plan.to_checkpoint_ref),
                other => panic!("expected a plan, got {other:?}"),
            };
            let to = "refA3".to_owned();
            assert_eq!(refs(2), (Some("refA2".to_owned()), to.clone()));
            assert_eq!(refs(1), (Some("refA1".to_owned()), to.clone()));
            assert_eq!(
                refs(0),
                (Some(checkpoint_ref_for_scope_ordinal("s-root", 0)), to)
            );
            assert_eq!(
                select_turn_range(&ctx, 1, 2).unwrap_err(),
                TurnRangeError::RefUnavailable {
                    turn_count: 2,
                    checkpoint: "to"
                }
            );
        }
    }

    #[test]
    fn excludes_ready_checkpoints_from_rolled_back_runs() {
        let mut ctx = base_context();
        ctx.runs.truncate(2);
        ctx.runs[1].status = "rolled_back".to_owned();
        ctx.checkpoints
            .retain(|c| c.scope_id == "s-root" && c.ordinal_within_scope <= 2);
        assert_eq!(
            select_turn_range(&ctx, 0, 2).unwrap_err(),
            TurnRangeError::TurnRangeUnavailable {
                requested_turn_count: 2,
                available_turn_count: 1
            }
        );
    }

    #[test]
    fn empty_range() {
        let ctx = base_context();
        assert_eq!(select_turn_range(&ctx, 1, 1).unwrap(), TurnRange::Empty);
        assert_eq!(select_turn_range(&ctx, 0, 0).unwrap(), TurnRange::Empty);
    }

    #[test]
    fn cases() {
        let ctx = base_context();
        let r0 = "refs/t3/orchestration-v2/checkpoints/ZjZjYzNkMTk4ZmVlODAzZTJkZjc2MzM3MGNkNTg4MDc/ordinal/0";
        let n = Some(vec![
            ("s-root".to_owned(), "/w/app".to_owned()),
            ("s-api".to_owned(), "/w/app/api".to_owned()),
        ]);

        // 2
        let res = select_turn_range(&ctx, 0, 2).unwrap();
        if let TurnRange::Plan(p) = res {
            assert_eq!(p.to_scope_id, "s-root");
            assert_eq!(p.to_checkpoint_ref, "refA2");
            assert_eq!(p.from_checkpoint_ref, Some(r0.to_owned()));
            assert_eq!(p.nested_scopes, n);
        } else {
            panic!("expected Plan");
        }

        // 3
        let res = select_turn_range(&ctx, 1, 2).unwrap();
        if let TurnRange::Plan(p) = res {
            assert_eq!(p.from_checkpoint_ref, Some("refA1".to_owned()));
        } else {
            panic!();
        }

        // 4
        let err = select_turn_range(&ctx, 0, 6).unwrap_err();
        assert_eq!(
            err,
            TurnRangeError::TurnRangeUnavailable {
                requested_turn_count: 6,
                available_turn_count: 5
            }
        );

        // 5
        let err = select_turn_range(&ctx, 2, 3).unwrap_err();
        assert_eq!(
            err,
            TurnRangeError::RefUnavailable {
                turn_count: 3,
                checkpoint: "to"
            }
        );

        // 6
        let res = select_turn_range(&ctx, 2, 4).unwrap();
        if let TurnRange::Plan(p) = res {
            assert_eq!(p.to_checkpoint_ref, "refA4");
            assert_eq!(p.from_checkpoint_ref, None);
        } else {
            panic!();
        }

        // 7
        let res = select_turn_range(&ctx, 2, 5).unwrap();
        if let TurnRange::Plan(p) = res {
            assert_eq!(p.from_checkpoint_ref, Some("refA2".to_owned()));
        } else {
            panic!();
        }

        // 8
        let err = select_turn_range(&ctx, 4, 5).unwrap_err();
        assert_eq!(
            err,
            TurnRangeError::RefUnavailable {
                turn_count: 4,
                checkpoint: "from"
            }
        );

        // 9 base with refA1 status error
        let mut ctx9 = base_context();
        if let Some(ck) = ctx9
            .checkpoints
            .iter_mut()
            .find(|c| c.checkpoint_ref == "refA1")
        {
            ck.status = "error".to_owned();
        }
        let err = select_turn_range(&ctx9, 1, 2).unwrap_err();
        assert_eq!(
            err,
            TurnRangeError::RefUnavailable {
                turn_count: 1,
                checkpoint: "from"
            }
        );

        // 10 base with s-root kind subagent
        let mut ctx10 = base_context();
        if let Some(sc) = ctx10
            .checkpoint_scopes
            .iter_mut()
            .find(|s| s.id == "s-root")
        {
            sc.kind = "subagent".to_owned();
        }
        let err = select_turn_range(&ctx10, 0, 2).unwrap_err();
        assert_eq!(
            err,
            TurnRangeError::RefUnavailable {
                turn_count: 0,
                checkpoint: "from"
            }
        );

        // 11 without s-root
        let mut ctx11 = base_context();
        ctx11.checkpoint_scopes.retain(|s| s.id != "s-root");
        let err = select_turn_range(&ctx11, 1, 2).unwrap_err();
        assert_eq!(err, TurnRangeError::WorkspacePathMissing);

        // 12 without s-api
        let mut ctx12 = base_context();
        ctx12.checkpoint_scopes.retain(|s| s.id != "s-api");
        ctx12.checkpoints.retain(|c| c.scope_id != "s-api");
        let res = select_turn_range(&ctx12, 1, 2).unwrap();
        if let TurnRange::Plan(p) = res {
            assert_eq!(p.nested_scopes, None);
        } else {
            panic!();
        }

        // 13 without refB0
        let mut ctx13 = base_context();
        ctx13.checkpoints.retain(|c| c.checkpoint_ref != "refB0");
        let res = select_turn_range(&ctx13, 0, 1).unwrap();
        if let TurnRange::Plan(p) = res {
            assert_eq!(p.from_checkpoint_ref, Some(r0.to_owned()));
            assert_eq!(
                p.nested_scopes,
                Some(vec![("s-root".to_owned(), "/w/app".to_owned())])
            );
        } else {
            panic!();
        }
        let res = select_turn_range(&ctx13, 1, 2).unwrap();
        if let TurnRange::Plan(p) = res {
            assert_eq!(p.nested_scopes, n);
        } else {
            panic!();
        }
    }

    #[test]
    fn starts_at_the_first_checkpoint_that_exists_when_turn_0_has_none() {
        let mut ctx = base_context();
        for checkpoint in &mut ctx.checkpoints {
            if checkpoint.checkpoint_ref == "refA0" {
                checkpoint.status = "missing".to_owned();
            }
        }
        let from = |to| match select_turn_range(&ctx, 0, to) {
            Ok(TurnRange::Plan(plan)) => plan.from_checkpoint_ref,
            other => panic!("expected a plan, got {other:?}"),
        };
        assert_eq!(from(2), Some("refA1".to_owned()));
        assert_eq!(from(5), Some("refA1".to_owned()));
        // Nothing exists before the only captured turn: git still reports the missing baseline.
        assert_eq!(from(1), Some(checkpoint_ref_for_scope_ordinal("s-root", 0)));
    }

    #[test]
    fn ref_ordinals() {
        let r0 = "refs/t3/orchestration-v2/checkpoints/ZjZjYzNkMTk4ZmVlODAzZTJkZjc2MzM3MGNkNTg4MDc/ordinal/0";
        assert_eq!(checkpoint_ref_for_scope_ordinal("s-root", 0), r0);
        assert_eq!(
            checkpoint_ref_for_scope_ordinal("scope:checkpoint-diff-v2:1", 7),
            "refs/t3/orchestration-v2/checkpoints/ZWFhMDVjMmI4NjQzYTEzNTY0YzdiNDczOWJhNGFkOWI/ordinal/7"
        );
        assert_eq!(
            checkpoint_ref_for_scope_ordinal("scope:é", 0),
            "refs/t3/orchestration-v2/checkpoints/YzU4MWNjMjhlMjBiYmJjMjcwODM1NGNjN2QwMDYzNjU/ordinal/0"
        );
    }

    #[test]
    fn error_json_cases() {
        let cases = vec![
            (
                TurnRangeError::ThreadNotFound,
                "t1",
                false,
                r#"{"_tag":"OrchestrationGetTurnDiffError","message":"Failed to load turn diff","cause":{"name":"CheckpointThreadNotFoundError","message":"Checkpoint invariant violation in CheckpointDiffQuery.getTurnDiff: Thread 't1' not found."}}"#,
            ),
            (
                TurnRangeError::TurnRangeUnavailable {
                    requested_turn_count: 6,
                    available_turn_count: 5,
                },
                "t1",
                true,
                r#"{"_tag":"OrchestrationGetFullThreadDiffError","message":"Failed to load full thread diff","cause":{"name":"CheckpointTurnRangeUnavailableError","message":"Checkpoint unavailable for thread t1 turn 6: Turn diff range exceeds current turn count: requested 6, current 5."}}"#,
            ),
            (
                TurnRangeError::RefUnavailable {
                    turn_count: 3,
                    checkpoint: "to",
                },
                "t1",
                false,
                r#"{"_tag":"OrchestrationGetTurnDiffError","message":"Failed to load turn diff","cause":{"name":"CheckpointRefUnavailableError","message":"Checkpoint unavailable for thread t1 turn 3: Checkpoint ref is unavailable for turn 3."}}"#,
            ),
            (
                TurnRangeError::WorkspacePathMissing,
                "t1",
                false,
                r#"{"_tag":"OrchestrationGetTurnDiffError","message":"Failed to load turn diff","cause":{"name":"CheckpointWorkspacePathMissingError","message":"Checkpoint invariant violation in CheckpointDiffQuery.getTurnDiff: Workspace path missing for thread 't1' when computing turn diff."}}"#,
            ),
        ];
        for (err, tid, full, expected) in cases {
            assert_eq!(
                serde_json::to_string(&error_json(&err, tid, full)).unwrap(),
                expected
            );
        }
    }
}
