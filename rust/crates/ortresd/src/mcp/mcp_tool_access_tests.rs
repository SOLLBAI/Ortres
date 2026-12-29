//! The cases of `apps/server/src/mcp/McpToolAccess.test.ts` and `McpToolAccess.race.test.ts`, and
//! what TypeScript answered for every rule, caller and argument
//! (`rust/fixtures/golden/mcp_parts/export.mjs`).

use std::collections::HashSet;

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::mcp::mcp_invocation_context::{
    ALL_MCP_CAPABILITIES, ClientModes, McpClientCaller, McpThreadCaller,
};
use crate::mcp::thread_access::read_thread;
use crate::mcp::thread_access::tests::Threads;

struct Golden {
    value: Value,
    threads: Threads,
}

fn golden() -> Golden {
    let value: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/golden/mcp_parts/mcp_tool_access.json"
    ))
    .unwrap();
    let mut threads = Threads::of(value["shells"].as_array().unwrap().clone());
    threads.unreadable = Some("thread:unreadable".to_owned());
    Golden { value, threads }
}

fn mode(value: &Value) -> Option<RuntimeMode> {
    [
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto,
        RuntimeMode::FullAccess,
    ]
    .into_iter()
    .find(|mode| value == mode.as_str())
}

fn interaction(value: &Value) -> Option<ProviderInteractionMode> {
    [
        ProviderInteractionMode::Default,
        ProviderInteractionMode::Plan,
    ]
    .into_iter()
    .find(|mode| value == mode.as_str())
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

fn scope(value: &Value) -> McpInvocationScope {
    let thread = value.get("thread").map(|thread| McpThreadCaller {
        thread_id: text(&thread["threadId"]),
        provider_session_id: text(&thread["providerSessionId"]),
        provider_instance_id: text(&thread["providerInstanceId"]),
        subagent: false,
    });
    let client = value.get("client").map(|client| McpClientCaller {
        session_id: text(&client["sessionId"]),
        label: text(&client["label"]),
        access: AuthMcpClientAccess::parse(client["access"].as_str().unwrap()).unwrap(),
        linked: client["linked"] == true,
        link_expires_at: None,
        narrowed_to: client.get("narrowedTo").map(|modes| ClientModes {
            runtime_mode: mode(&modes["runtimeMode"]).unwrap(),
            interaction_mode: interaction(&modes["interactionMode"]).unwrap(),
        }),
        sender_thread: None,
        hosted_app_url: None,
    });
    let capabilities: HashSet<_> = ALL_MCP_CAPABILITIES
        .into_iter()
        .filter(|capability| {
            value["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == capability.as_str())
        })
        .collect();
    McpInvocationScope {
        environment_id: text(&value["environmentId"]),
        capabilities,
        issued_at: 0.0,
        request_namespace: text(&value["requestNamespace"]),
        thread,
        client,
        linked_environments: value["linkedEnvironments"].as_bool(),
        runtime_mode_ceiling: mode(&value["runtimeModeCeiling"]),
        workflows: false,
        origin: None,
        forge: None,
    }
}

/// The probe toolkit of the TypeScript tests: each tool name is one rule.
fn access<'a>(tool: &str, args: &Value, named: &'a [Option<&'a str>]) -> Access<'a> {
    let requested = RequestedModes {
        runtime_mode: mode(&args["runtimeMode"]),
        interaction_mode: interaction(&args["interactionMode"]),
    };
    match tool {
        "reads" => Access::Reads,
        "reads_as_caller" => Access::ReadsAsCaller,
        "acts_as_caller" => Access::ActsAsCaller,
        "writes" => Access::Writes {
            linked_callers_allowed: false,
        },
        "writes_linked_allowed" => Access::Writes {
            linked_callers_allowed: true,
        },
        "writes_with_capability" => Access::WritesWithCapability,
        "writes_threads" => Access::WritesThreads { threads: named },
        "starts_threads" => Access::StartsThreads {
            requested,
            linked: LinkedStart::Stamped,
        },
        "starts_threads_unlinked" => Access::StartsThreads {
            requested,
            linked: LinkedStart::Refused("start a team"),
        },
        "writes_environment" => Access::WritesEnvironment {
            linked_callers_allowed: false,
        },
        "writes_environment_linked_allowed" => Access::WritesEnvironment {
            linked_callers_allowed: true,
        },
        "writes_owner_work" => Access::WritesOwnerWork {
            what: "drive owner work",
        },
        "either" if args.get("threadId").is_none() => Access::ActsAsCaller,
        "either" => Access::WritesThreads { threads: named },
        other => panic!("unknown probe tool {other}"),
    }
}

fn ran(tool: &str, checked: &Checked<'_>) -> Value {
    match checked.started() {
        Some(started) if tool == "starts_threads" => json!({ "ran": format!(
            "{}/{} {}",
            started.runtime_mode.as_str(),
            started.interaction_mode.as_str(),
            serde_json::to_string(&started.link_origin).unwrap(),
        ) }),
        _ => json!({ "ran": "ran" }),
    }
}

fn refused(failure: OrchestratorMcpFailure) -> Value {
    json!({ "code": failure.code, "message": failure.message })
}

async fn call(tool: &str, scope: &McpInvocationScope, threads: &Threads, args: &Value) -> Value {
    let named = [args["threadId"].as_str()];
    match check_here(&access(tool, args, &named), scope, threads).await {
        Ok(checked) => ran(tool, &checked),
        Err(failure) => refused(failure),
    }
}

async fn call_linked(
    tool: &str,
    scope: &McpInvocationScope,
    threads: &Threads,
    args: &Value,
) -> Value {
    let named = [args["threadId"].as_str()];
    let environment_id = args["environmentId"].as_str().map(str::to_owned);
    let access = access(tool, args, &named);
    match route(&access, scope, threads, environment_id).await {
        Ok(Route::Here(checked)) => ran(tool, &checked),
        Ok(Route::Linked(target)) => json!({ "ran": format!("{tool} in {target}") }),
        Err(failure) => refused(failure),
    }
}

#[tokio::test]
async fn answers_every_rule_caller_and_argument_as_typescript_does() {
    let Golden { value, threads } = golden();
    for (key, linked) in [("access", false), ("linked", true)] {
        let cases = value[key].as_array().unwrap();
        assert!(cases.len() > 500, "{key}");
        for case in cases {
            let tool = case["tool"].as_str().unwrap();
            let scope = scope(&value["scopes"][case["scope"].as_str().unwrap()]);
            let args = &case["args"];
            let output = if linked {
                call_linked(tool, &scope, &threads, args).await
            } else {
                call(tool, &scope, &threads, args).await
            };
            assert_eq!(output, case["output"], "{tool} {} {args}", case["scope"]);
        }
    }
}

#[tokio::test]
async fn names_a_missing_thread_as_typescript_does() {
    let Golden { value, threads } = golden();
    for case in value["notFound"].as_array().unwrap() {
        let scope = scope(&value["scopes"][case["scope"].as_str().unwrap()]);
        let failure = read_thread(
            &scope,
            &threads,
            case["threadId"].as_str(),
            &[],
            Default::default(),
        )
        .await
        .map(drop)
        .unwrap_err();
        assert_eq!(
            refused(failure),
            case["output"],
            "{} {}",
            case["scope"],
            case["threadId"]
        );
    }
}

/// The table `%s from %o with %o: %s`; the callers are named as in the fixture.
#[tokio::test]
async fn refuses_or_runs_each_rule_from_each_caller() {
    const ENDED: &str = "thread:ended";
    const SUPERVISED: &str = "thread:supervised";
    const PLAN: &str = "thread:plan";
    const FULL: &str = "thread:full-access";
    const BACKGROUND: &str = "thread:background";
    const OLD: &str = "thread:old-provider";
    const SUPERVISED_CLIENT: &str = "client approval-required";
    const FULL_CLIENT: &str = "client full-access";
    const READ_ONLY: &str = "client read-only";
    const LINKED: &str = "linked approval-required";
    const FULL_LINKED: &str = "linked full-access";
    const PARENT: &str = "parent_not_active";
    const DENIED: &str = "capability_denied";
    const RUNTIME: &str = "runtime_mode_escalation_denied";
    const INTERACTION: &str = "interaction_mode_escalation_denied";

    let Golden { value, threads } = golden();
    let none = json!({});
    let thread = |id: &str| json!({ "threadId": id });
    let runtime = |mode: &str| json!({ "runtimeMode": mode });
    let rows: Vec<(&str, &str, Value, &str)> = vec![
        ("reads", ENDED, none.clone(), "ran"),
        ("reads", SUPERVISED_CLIENT, none.clone(), "ran"),
        ("reads", READ_ONLY, none.clone(), "ran"),
        ("writes", READ_ONLY, none.clone(), DENIED),
        ("writes_threads", READ_ONLY, thread(SUPERVISED), DENIED),
        ("starts_threads", READ_ONLY, none.clone(), DENIED),
        ("writes_environment", READ_ONLY, none.clone(), DENIED),
        ("reads_as_caller", ENDED, none.clone(), "ran"),
        ("acts_as_caller", SUPERVISED, none.clone(), "ran"),
        ("acts_as_caller", ENDED, none.clone(), PARENT),
        ("acts_as_caller", BACKGROUND, none.clone(), "ran"),
        ("acts_as_caller", OLD, none.clone(), PARENT),
        ("acts_as_caller", "mismatched", none.clone(), PARENT),
        ("acts_as_caller", "thread:archived", none.clone(), PARENT),
        (
            "acts_as_caller",
            "thread:unknown-owner",
            none.clone(),
            PARENT,
        ),
        ("writes", SUPERVISED, none.clone(), "ran"),
        ("writes", ENDED, none.clone(), PARENT),
        ("writes", BACKGROUND, none.clone(), "ran"),
        ("writes", OLD, none.clone(), PARENT),
        ("writes", SUPERVISED_CLIENT, none.clone(), "ran"),
        ("writes", "previewOnly", none.clone(), DENIED),
        ("writes_environment", "previewOnly", none.clone(), DENIED),
        ("writes_with_capability", "previewOnly", none.clone(), "ran"),
        ("writes_with_capability", READ_ONLY, none.clone(), DENIED),
        ("writes_with_capability", ENDED, none.clone(), PARENT),
        ("writes", LINKED, none.clone(), DENIED),
        ("writes_with_capability", LINKED, none.clone(), DENIED),
        ("writes", FULL_LINKED, none.clone(), "ran"),
        ("writes_with_capability", FULL_LINKED, none.clone(), "ran"),
        ("writes_threads", SUPERVISED, none.clone(), "ran"),
        ("writes_threads", SUPERVISED, thread(PLAN), "ran"),
        ("writes_threads", SUPERVISED, thread(FULL), RUNTIME),
        ("writes_threads", PLAN, thread(SUPERVISED), INTERACTION),
        ("writes_threads", FULL, thread(SUPERVISED), "ran"),
        ("writes_threads", ENDED, thread(SUPERVISED), PARENT),
        (
            "writes_threads",
            SUPERVISED_CLIENT,
            thread(SUPERVISED),
            "ran",
        ),
        ("writes_threads", SUPERVISED_CLIENT, thread(FULL), RUNTIME),
        (
            "writes_threads",
            SUPERVISED,
            thread("thread:missing"),
            "ran",
        ),
        (
            "starts_threads",
            SUPERVISED,
            none.clone(),
            "approval-required/default",
        ),
        (
            "starts_threads",
            SUPERVISED,
            runtime("full-access"),
            RUNTIME,
        ),
        (
            "starts_threads",
            PLAN,
            none.clone(),
            "approval-required/plan",
        ),
        (
            "starts_threads",
            PLAN,
            json!({ "interactionMode": "default" }),
            INTERACTION,
        ),
        (
            "starts_threads",
            FULL,
            json!({ "runtimeMode": "auto", "interactionMode": "plan" }),
            "auto/plan",
        ),
        ("starts_threads", ENDED, none.clone(), PARENT),
        (
            "starts_threads",
            SUPERVISED_CLIENT,
            none.clone(),
            "approval-required/default",
        ),
        (
            "starts_threads",
            SUPERVISED_CLIENT,
            runtime("auto"),
            RUNTIME,
        ),
        (
            "starts_threads",
            FULL_CLIENT,
            runtime("full-access"),
            "full-access/default",
        ),
        ("writes_environment", FULL, none.clone(), "ran"),
        ("writes_environment", SUPERVISED, none.clone(), DENIED),
        ("writes_environment", PLAN, none.clone(), DENIED),
        ("writes_environment", FULL_CLIENT, none.clone(), "ran"),
        (
            "writes_environment",
            SUPERVISED_CLIENT,
            none.clone(),
            DENIED,
        ),
        ("writes_owner_work", FULL, none.clone(), "ran"),
        ("writes_owner_work", SUPERVISED, none.clone(), DENIED),
        ("writes_owner_work", PLAN, none.clone(), DENIED),
        ("writes_owner_work", ENDED, none.clone(), PARENT),
        ("writes_owner_work", FULL_CLIENT, none.clone(), "ran"),
        ("writes_owner_work", SUPERVISED_CLIENT, none.clone(), DENIED),
        ("writes_owner_work", READ_ONLY, none.clone(), DENIED),
        ("writes_owner_work", LINKED, none.clone(), DENIED),
        ("writes_owner_work", FULL_LINKED, none.clone(), "ran"),
        ("writes_owner_work", "atCeiling", none.clone(), "ran"),
        ("writes_environment", "atCeiling", none.clone(), DENIED),
    ];
    for (tool, caller, args, expected) in rows {
        let output = call(tool, &scope(&value["scopes"][caller]), &threads, &args).await;
        let outcome = output["code"]
            .as_str()
            .or_else(|| output["ran"].as_str()?.split(' ').next());
        assert_eq!(outcome, Some(expected), "{tool} from {caller} with {args}");
    }
}

#[tokio::test]
async fn refuses_a_change_when_the_calling_thread_cannot_be_read() {
    let Golden { value, mut threads } = golden();
    threads.unreadable = Some("thread:supervised".to_owned());
    let scope = scope(&value["scopes"]["thread:supervised"]);
    let output = call("writes", &scope, &threads, &json!({})).await;
    assert_eq!(output["code"], "orchestration_error");
}

#[test]
fn refuses_a_linked_environment_to_a_tool_that_acts_as_its_calling_thread() {
    let has_remote = Access::ActsAsCaller.has_remote_check();
    assert_eq!(
        validate_declaration("acts_as_caller", has_remote, true, true),
        Err("acts_as_caller takes a linked environment, but it acts as its calling thread, which is here.".to_owned())
    );
}

#[test]
fn refuses_to_build_a_thread_bound_tool_that_outside_clients_would_be_offered() {
    let has_remote = Access::ReadsAsCaller.has_remote_check();
    assert_eq!(
        validate_declaration("reads_as_caller", has_remote, false, false),
        Err(
            "reads_as_caller acts as its calling thread, so outside clients must not be offered it."
                .to_owned()
        )
    );
    assert_eq!(validate_declaration("reads", true, false, true), Ok(()));
}

#[tokio::test]
async fn refuses_an_outside_client_behind_discovery() {
    let Golden { value, threads } = golden();
    let scope = scope(&value["scopes"]["client full-access"]);
    for tool in ["reads_as_caller", "acts_as_caller"] {
        let output = call(tool, &scope, &threads, &json!({})).await;
        assert_eq!(output["code"], "thread_credential_required", "{tool}");
    }
}

/// `writesThreads against a mode raise`. The orchestrator's own recheck is stood in for: it fills
/// the slot of the limit it runs under.
#[tokio::test]
async fn refuses_the_write_when_the_user_raises_the_thread_after_the_check() {
    let Golden { value, threads } = golden();
    let scope = scope(&value["scopes"]["client approval-required"]);
    let named = [Some("thread:supervised")];
    let access = Access::WritesThreads { threads: &named };
    let checked = check_here(&access, &scope, &threads).await.unwrap();
    assert_eq!(checked.escalation_denied(), None);
    checked
        .limited(async {
            let limit = ortres_orchestration::orchestrator::dispatch_mode_limit().unwrap();
            assert_eq!(limit.runtime_mode, limit::RuntimeMode::ApprovalRequired);
            *limit.refused.unwrap().lock().unwrap() = Some(limit::DispatchModeRefusal {
                thread_id: "thread:supervised".to_owned(),
                runtime_mode: limit::RuntimeMode::FullAccess,
                interaction_mode: limit::ProviderInteractionMode::Default,
                mode: limit::ExceededMode::Runtime,
            });
        })
        .await;
    assert_eq!(
        checked.escalation_denied(),
        Some(OrchestratorMcpFailure {
            code: "runtime_mode_escalation_denied",
            message: "Thread thread:supervised now runs in full-access/default mode, above this caller's. Its user changed it while this call ran.".to_owned(),
        })
    );
}

#[test]
fn takes_environment_id_only_from_the_tools_that_run_there() {
    let mut params = json!({ "environmentId": "box", "threadId": "t" });
    assert_eq!(
        take_environment_id("t3_thread_move", &mut params),
        None,
        "not a linked tool"
    );
    assert_eq!(
        take_environment_id("t3_thread_send", &mut params),
        Some("box".to_owned())
    );
    assert_eq!(params, json!({ "threadId": "t" }));
}

/// A `ToolHandler` returns a `Send` future, so the checks it awaits must be too.
#[test]
fn checks_a_call_in_a_future_a_tool_handler_may_return() {
    fn sendable<T: Send>(_: T) {}
    let Golden { value, threads } = golden();
    let scope = scope(&value["scopes"]["client full-access"]);
    sendable(check_here(&Access::Reads, &scope, &threads));
    sendable(route(&Access::Reads, &scope, &threads, None));
}
