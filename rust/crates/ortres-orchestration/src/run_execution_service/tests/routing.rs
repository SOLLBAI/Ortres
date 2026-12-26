use pretty_assertions::assert_eq;

use super::*;

fn identity(thread: &str, run: &str, attempt: &str, provider_thread: &str) -> RouteIdentity {
    RouteIdentity {
        thread_id: thread.to_owned(),
        run_id: run.to_owned(),
        attempt_id: attempt.to_owned(),
        provider_thread_id: provider_thread.to_owned(),
    }
}

fn routing(identity: &RouteIdentity, provider_turn_id: Option<&str>) -> ProviderEventRoutingState {
    make_provider_event_routing_state(ProviderEventRoutingInput {
        identity,
        inherited_background_turn_items: &[],
        provider_turn_id,
        related_thread_ids: &[],
        related_provider_thread_ids: &[],
    })
}

fn route(
    event: &Value,
    identity: &RouteIdentity,
    state: &ProviderEventRoutingState,
) -> (bool, ProviderEventRoutingState) {
    let (accepted, next) = route_provider_event(event, identity, state);
    (accepted, next.into_owned())
}

fn accepts(event: &Value, identity: &RouteIdentity, state: &ProviderEventRoutingState) -> bool {
    route_provider_event(event, identity, state).0
}

fn completed(identity: &RouteIdentity, provider_turn_id: &str) -> Value {
    json!({
        "type": "turn.terminal",
        "driver": DRIVER,
        "providerThreadId": identity.provider_thread_id,
        "providerTurnId": provider_turn_id,
        "runOrdinal": 1,
        "status": "completed",
        "failure": null,
        "threadDisposition": "reusable",
    })
}

fn child_created(root: &str, child: &str, parent: &str) -> Value {
    json!({
        "type": "app_thread.created",
        "driver": DRIVER,
        "appThread": {
            "id": child,
            "lineage": {
                "parentThreadId": parent,
                "relationshipToParent": "subagent",
                "rootThreadId": root,
            },
        },
    })
}

#[test]
fn routes_shared_runtime_events_only_to_their_owning_root_run() {
    let first = identity(
        "thread:first",
        "run:first",
        "attempt:first",
        "provider-thread:first",
    );
    let second = identity(
        "thread:second",
        "run:second",
        "attempt:second",
        "provider-thread:second",
    );
    let turn_event = json!({
        "type": "provider_turn.updated",
        "driver": DRIVER,
        "threadId": first.thread_id,
        "providerTurn": {
            "id": "provider-turn:first",
            "providerThreadId": first.provider_thread_id,
            "nodeId": "node:first",
            "runAttemptId": first.attempt_id,
            "nativeTurnRef": null,
            "ordinal": 1,
            "status": "running",
            "startedAt": AT,
            "completedAt": null,
        },
    });
    let message_event = json!({
        "type": "message.updated",
        "driver": DRIVER,
        "message": {
            "id": "message:first",
            "threadId": first.thread_id,
            "runId": first.run_id,
            "nodeId": "node:first",
            "role": "assistant",
            "text": "first only",
            "streaming": false,
        },
    });
    let terminal_event = completed(&first, "provider-turn:first");

    let (first_accepted, first_after) = route(&turn_event, &first, &routing(&first, None));
    let (second_accepted, second_after) = route(&turn_event, &second, &routing(&second, None));
    assert!(first_accepted);
    assert!(!second_accepted);
    assert!(accepts(&message_event, &first, &first_after));
    assert!(!accepts(&message_event, &second, &second_after));
    assert!(accepts(&terminal_event, &first, &first_after));
    assert!(!accepts(&terminal_event, &second, &second_after));
}

#[test]
fn routes_only_enrolled_workflow_members_after_the_root_turn_ends() {
    let root = "thread:late-child";
    let root_turn = "provider-turn:late-child";
    let identity = identity(
        root,
        "run:late-child",
        "attempt:late-child",
        "provider-thread:late-child",
    );
    let early = "thread:late-child:early";
    let late = "thread:late-child:late";
    let created = |child: &str, parent: &str| child_created(root, child, parent);

    let initial = routing(&identity, Some(root_turn));
    let (accepted, live) = route(&created(early, root), &identity, &initial);
    assert!(accepted);
    let descendant = "thread:late-child:existing-descendant";
    let (accepted, with_descendant) = route(&created(descendant, early), &identity, &live);
    assert!(accepted);
    let terminal = completed(&identity, root_turn);
    let (accepted, ended) = route(&terminal, &identity, &with_descendant);
    assert!(accepted);
    assert!(ended.owned_thread_ids.contains(early));
    let (accepted, after_late) = route(&created(late, root), &identity, &ended);
    assert!(!accepted);
    assert!(!after_late.owned_thread_ids.contains(late));

    let member = "thread:late-child:workflow-member";
    assert!(!accepts(&created(member, early), &identity, &ended));
    let coordinator = json!({
        "id": "node:late-child:workflow",
        "threadId": root,
        "runId": identity.run_id,
        "origin": "provider_native",
        "providerThreadId": null,
        "childThreadId": early,
        "status": "running",
        "workflow": {
            "phases": [],
            "agents": [
                { "index": 0, "label": "Reviewer", "state": "running", "childThreadId": member },
            ],
        },
    });
    let foreign = with(
        coordinator.clone(),
        [
            ("threadId", json!(early)),
            ("childThreadId", json!(descendant)),
            ("runId", json!("run:late-child:new")),
        ],
    );
    let updated = |subagent: &Value| json!({ "type": "subagent.updated", "driver": DRIVER, "subagent": subagent });
    let (accepted, after_foreign) = route(&updated(&foreign), &identity, &ended);
    assert!(accepted);
    assert!(!accepts(
        &created(member, descendant),
        &identity,
        &after_foreign
    ));
    let (accepted, after_workflow) = route(&updated(&coordinator), &identity, &ended);
    assert!(accepted);
    assert!(!accepts(&created(member, root), &identity, &after_workflow));
    let (accepted, after_member) = route(&created(member, early), &identity, &after_workflow);
    assert!(accepted);
    assert!(after_member.owned_thread_ids.contains(member));
    let unrelated = created("thread:late-child:unrelated-member", late);
    assert!(!accepts(&unrelated, &identity, &ended));
    let unrelated_descendant = "thread:late-child:unrelated-descendant";
    let (accepted, after_unrelated) = route(
        &created(unrelated_descendant, early),
        &identity,
        &after_workflow,
    );
    assert!(!accepted);
    assert!(
        !after_unrelated
            .owned_thread_ids
            .contains(unrelated_descendant)
    );
}

#[test]
fn moves_a_child_thread_to_the_run_that_shows_its_subagent_now() {
    let root = "thread:handoff";
    let root_turn = "provider-turn:handoff";
    let first = identity(
        root,
        "run:handoff:1",
        "attempt:handoff:1",
        "provider-thread:handoff",
    );
    let resumed = "thread:handoff:resumed";
    let sibling = "thread:handoff:sibling";
    let provider_thread_of = |child: &str| format!("provider-thread:{child}");
    let subagent = |child: &str, run_id: &str| {
        json!({
            "type": "subagent.updated",
            "driver": DRIVER,
            "subagent": {
                "id": format!("node:{child}"),
                "threadId": root,
                "runId": run_id,
                "origin": "provider_native",
                "providerThreadId": provider_thread_of(child),
                "childThreadId": child,
                "status": "running",
            },
        })
    };
    let child_message = |child: &str| {
        json!({
            "type": "message.updated",
            "driver": DRIVER,
            "message": { "id": format!("message:{child}"), "threadId": child, "runId": null },
        })
    };
    let child_turn = |child: &str, ordinal: u32| {
        json!({
            "type": "provider_turn.updated",
            "driver": DRIVER,
            "providerTurn": {
                "id": format!("provider-turn:{child}:{ordinal}"),
                "providerThreadId": provider_thread_of(child),
                "runAttemptId": null,
                "status": "running",
            },
        })
    };
    let related = make_provider_event_routing_state(ProviderEventRoutingInput {
        identity: &first,
        inherited_background_turn_items: &[],
        provider_turn_id: Some(root_turn),
        related_thread_ids: &[resumed.to_owned(), sibling.to_owned()],
        related_provider_thread_ids: &[provider_thread_of(resumed), provider_thread_of(sibling)],
    });
    let (_, ended) = route(&completed(&first, root_turn), &first, &related);
    let (accepted, with_child_turn) = route(&child_turn(resumed, 1), &first, &ended);
    assert!(accepted);
    let (accepted, after_move) = route(
        &subagent(resumed, "run:handoff:2"),
        &first,
        &with_child_turn,
    );
    assert!(!accepted);
    assert!(!accepts(&child_message(resumed), &first, &after_move));
    assert!(accepts(&child_message(sibling), &first, &after_move));
    assert!(!accepts(&child_turn(resumed, 1), &first, &after_move));
    assert!(!accepts(&child_turn(resumed, 2), &first, &after_move));
    assert!(accepts(&child_turn(sibling, 1), &first, &after_move));
    assert!(accepts(
        &subagent(sibling, &first.run_id),
        &first,
        &after_move
    ));

    let resuming = identity(
        root,
        "run:handoff:2",
        "attempt:handoff:2",
        "provider-thread:handoff",
    );
    let state = routing(&resuming, Some("provider-turn:handoff:2"));
    assert!(!accepts(&child_message(resumed), &resuming, &state));
    let (accepted, after_take) = route(&subagent(resumed, &resuming.run_id), &resuming, &state);
    assert!(accepted);
    assert!(accepts(&child_message(resumed), &resuming, &after_take));
}

#[test]
fn does_not_route_a_superseded_attempt_through_a_reused_provider_thread() {
    let new_attempt = identity(
        "thread:restart",
        "run:restart",
        "attempt:restart:new",
        "provider-thread:restart",
    );
    let old_turn_event = json!({
        "type": "provider_turn.updated",
        "driver": DRIVER,
        "threadId": "thread:restart",
        "providerTurn": {
            "id": "provider-turn:restart:old",
            "providerThreadId": "provider-thread:restart",
            "nodeId": "node:restart:old",
            "runAttemptId": "attempt:restart:old",
            "nativeTurnRef": null,
            "ordinal": 1,
            "status": "interrupted",
            "startedAt": null,
            "completedAt": null,
        },
    });
    let state = routing(&new_attempt, None);
    assert!(!accepts(&old_turn_event, &new_attempt, &state));
}

#[test]
fn routes_only_exact_same_thread_background_items_inherited_from_settled_runs() {
    let identity = identity(
        "thread:inherited",
        "run:inherited:current",
        "attempt:inherited:current",
        "provider-thread:inherited:current",
    );
    let initial = make_provider_event_routing_state(ProviderEventRoutingInput {
        identity: &identity,
        inherited_background_turn_items: &[InheritedBackgroundTurnItemRoute {
            id: "turn-item:inherited".to_owned(),
            run_id: "run:inherited:prior".to_owned(),
        }],
        provider_turn_id: None,
        related_thread_ids: &[],
        related_provider_thread_ids: &[],
    });
    let item = json!({
        "id": "turn-item:inherited",
        "threadId": "thread:inherited",
        "runId": "run:inherited:prior",
        "providerTurnId": null,
        "ordinal": 1,
        "type": "subagent",
        "status": "running",
    });
    let updated = |key: &str, value: &str| {
        let turn_item = with(item.clone(), [(key, json!(value))]);
        json!({ "type": "turn_item.updated", "driver": DRIVER, "turnItem": turn_item })
    };
    let running = updated("status", "running");

    let (accepted, after_running) = route(&running, &identity, &initial);
    assert!(accepted);
    for (key, value) in [
        ("runId", "run:inherited:unrelated"),
        ("id", "turn-item:inherited:unrelated"),
        ("threadId", "thread:inherited:other"),
        ("type", "reasoning"),
    ] {
        assert!(
            !accepts(&updated(key, value), &identity, &after_running),
            "{key}"
        );
    }

    let terminal = updated("status", "completed");
    let (accepted, after_terminal) = route(&terminal, &identity, &after_running);
    assert!(accepted);
    assert!(
        !accepts(&running, &identity, &after_terminal),
        "a nonterminal replay must not resurrect an inherited terminal",
    );
}

#[test]
fn routes_an_earlier_runs_plan_rows_to_this_threads_active_root_turn_only() {
    let root_turn = "provider-turn:earlier-plan:current";
    let identity = identity(
        "thread:earlier-plan",
        "run:earlier-plan:current",
        "attempt:earlier-plan:current",
        "provider-thread:earlier-plan",
    );
    let active = routing(&identity, Some(root_turn));
    let row = |item_type: &str| {
        json!({
            "type": "turn_item.updated",
            "driver": DRIVER,
            "turnItem": {
                "id": format!("turn-item:earlier-plan:{item_type}"),
                "threadId": "thread:earlier-plan",
                "runId": "run:earlier-plan:prior",
                "type": item_type,
            },
        })
    };
    let plan = |thread_id: &str| {
        json!({
            "type": "plan.updated",
            "driver": DRIVER,
            "plan": { "threadId": thread_id, "runId": "run:earlier-plan:prior" },
        })
    };
    let (_, ended) = route(&completed(&identity, root_turn), &identity, &active);

    assert!(accepts(&row("todo_list"), &identity, &active));
    assert!(accepts(&plan("thread:earlier-plan"), &identity, &active));
    assert!(!accepts(
        &plan("thread:earlier-plan:other"),
        &identity,
        &active
    ));
    assert!(!accepts(&row("reasoning"), &identity, &active));
    assert!(!accepts(&row("todo_list"), &identity, &ended));
    assert!(!accepts(&plan("thread:earlier-plan"), &identity, &ended));
}

#[test]
fn selects_only_live_background_items_from_non_completed_settled_prior_runs() {
    let thread = "thread:selection";
    let other_thread = "thread:selection:other";
    let provider_thread = "provider-thread:selection:current";
    let run = |id: &str, ordinal: i64, status: &str, thread_id: &str| json!({ "id": id, "threadId": thread_id, "ordinal": ordinal, "status": status });
    let item = |id: &str, run_id: &str| {
        json!({
            "id": id,
            "threadId": thread,
            "runId": run_id,
            "providerThreadId": provider_thread,
            "type": "subagent",
            "status": "running",
        })
    };
    let changed =
        |id: &str, key: &str, value: &str| with(item(id, "run:interrupted"), [(key, json!(value))]);
    let selected =
        select_inherited_background_turn_items(SelectInheritedBackgroundTurnItemsInput {
            thread_id: thread,
            current_provider_thread_id: provider_thread,
            current_run_ordinal: 6,
            runs: &[
                run("run:interrupted", 1, "interrupted", thread),
                run("run:failed", 2, "failed", thread),
                run("run:cancelled", 3, "cancelled", thread),
                run("run:completed", 4, "completed", thread),
                run("run:rolled-back", 5, "rolled_back", thread),
                run("run:current", 6, "running", thread),
                run("run:other", 1, "interrupted", other_thread),
            ],
            turn_items: &[
                item("turn-item:live", "run:interrupted"),
                item("turn-item:failed", "run:failed"),
                item("turn-item:cancelled", "run:cancelled"),
                item("turn-item:completed-run", "run:completed"),
                changed("turn-item:terminal", "status", "completed"),
                changed("turn-item:ordinary", "type", "reasoning"),
                item("turn-item:rolled-back", "run:rolled-back"),
                changed("turn-item:other-thread", "threadId", other_thread),
                changed(
                    "turn-item:foreign-provider",
                    "providerThreadId",
                    "provider-thread:selection:foreign-session",
                ),
            ],
        });
    let selected: Vec<_> = (selected.iter())
        .map(|item| (item.id.as_str(), item.run_id.as_str()))
        .collect();
    assert_eq!(
        selected,
        [
            ("turn-item:live", "run:interrupted"),
            ("turn-item:failed", "run:failed"),
            ("turn-item:cancelled", "run:cancelled"),
        ]
    );
}

#[test]
fn does_not_carry_interrupted_or_still_running_child_ownership_into_later_attempts() {
    assert!(!can_route_related_subagent("interrupted"));
    assert!(!can_route_related_subagent("failed"));
    assert!(!can_route_related_subagent("cancelled"));
    assert!(can_route_related_subagent("completed"));
    assert!(!can_route_related_subagent("running"));

    let identity = identity(
        "thread:next-attempt",
        "run:next-attempt",
        "attempt:next-attempt",
        "provider-thread:next-attempt",
    );
    let late_child_node = json!({
        "type": "node.updated",
        "driver": DRIVER,
        "node": {
            "id": "node:child:interrupted",
            "threadId": "thread:child:interrupted",
            "runId": null,
            "parentNodeId": null,
            "rootNodeId": "node:child:interrupted",
            "kind": "root_turn",
            "status": "completed",
            "countsForRun": false,
            "providerThreadId": null,
        },
    });
    assert!(!accepts(
        &late_child_node,
        &identity,
        &routing(&identity, None)
    ));
}
