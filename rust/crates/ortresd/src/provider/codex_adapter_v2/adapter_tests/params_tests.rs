use ortres_provider::claude_model_catalog::ServerProviderModel;
use ortres_provider::codex_developer_instructions::T3CodeToolAvailability;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2AppContextEntry, ProviderAdapterV2RuntimePolicy, ProviderInteractionMode,
    RuntimeMode,
};
use ortres_provider::provider_core::server_library_assets::LibraryMcpSelection;
use ortres_provider::provider_options::{ModelSelection, OptionValue, ProviderOptionSelection};
use ortres_provider::text_delta_coalescer::{ProviderTextDeltaCoalescer, ProviderTextDeltaUpdate};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::params::{
    CodexCyberAccess, CodexTurnStartInput, build_codex_turn_start_params,
    can_reuse_codex_context_usage, codex_library_mcp_servers, codex_provider_turn_token_usage,
    normalize_codex_thread_load_model_selection,
};
use super::harness::{keys, model_selection, runtime_policy};

const T3_TOOLS: T3CodeToolAvailability = T3CodeToolAvailability {
    browser: true,
    device: false,
};

fn policy(runtime_mode: RuntimeMode) -> ProviderAdapterV2RuntimePolicy {
    ProviderAdapterV2RuntimePolicy {
        runtime_mode,
        cwd: None,
        ..runtime_policy()
    }
}

fn selection(options: &[(&str, &str)]) -> ModelSelection {
    let options: Vec<_> = options
        .iter()
        .map(|(id, value)| ProviderOptionSelection {
            id: (*id).to_owned(),
            value: OptionValue::String((*value).to_owned()),
        })
        .collect();
    ModelSelection {
        options: (!options.is_empty()).then_some(options),
        ..model_selection()
    }
}

fn input<'a>(
    runtime_policy: &'a ProviderAdapterV2RuntimePolicy,
    model_selection: &'a ModelSelection,
    codex_input: &'a [Value],
) -> CodexTurnStartInput<'a> {
    CodexTurnStartInput {
        native_thread_id: "native-thread",
        codex_input,
        runtime_policy,
        model_selection,
        models: &[],
        t3_mcp: None,
        omit_service_tier: false,
        app_context: &[],
        cyber_access: None,
        configured_reasoning_summary: None,
    }
}

// CodexAdapterV2.test.ts:96
#[test]
fn uses_the_current_context_rather_than_cumulative_processed_tokens() {
    let usage = codex_provider_turn_token_usage(
        &json!({
            "total": {
                "totalTokens": 180_000, "inputTokens": 160_000, "cachedInputTokens": 20_000,
                "outputTokens": 20_000, "reasoningOutputTokens": 5_000,
            },
            "last": {
                "totalTokens": 50_000, "inputTokens": 45_000, "cachedInputTokens": 10_000,
                "outputTokens": 5_000, "reasoningOutputTokens": 1_000,
            },
            "modelContextWindow": 200_000,
        }),
        "2026-08-29T00:00:00.000Z",
    );
    assert_eq!(
        usage,
        json!({
            "usedTokens": 50_000,
            "maxTokens": 200_000,
            "inputTokens": 45_000,
            "cachedInputTokens": 10_000,
            "outputTokens": 5_000,
            "reasoningOutputTokens": 1_000,
            "updatedAt": "2026-08-29T00:00:00.000Z",
        })
    );
}

// CodexAdapterV2.test.ts:131
#[test]
fn flushes_buffered_text_synchronously_before_item_and_turn_completion() {
    let update = |item: &str, text: &str| ProviderTextDeltaUpdate {
        turn_id: "turn-1".to_owned(),
        item_id: item.to_owned(),
        text: text.to_owned(),
        completed: true,
    };
    let mut coalescer = ProviderTextDeltaCoalescer::new(50);
    coalescer.append(0, "turn-1", "message-1", "item final");
    let (completed, text) = coalescer.complete("turn-1", "message-1", None, true);
    assert_eq!(text, "item final");
    assert_eq!(completed, Some(update("message-1", "item final")));
    coalescer.append(0, "turn-1", "message-2", "turn final");
    assert_eq!(
        coalescer.flush_turn("turn-1"),
        [update("message-2", "turn final")]
    );
    assert_eq!(coalescer.flush_due(50), []);
}

// CodexAdapterV2.test.ts:161
#[test]
fn gives_a_command_launched_library_server_time_to_download_its_package() {
    let selection: LibraryMcpSelection = LibraryMcpSelection {
        servers: serde_json::from_value(json!([
            {
                "name": "sequential-thinking",
                "transport": "stdio",
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-sequential-thinking@2.2.1"],
            },
            {
                "name": "remote", "transport": "http", "args": [],
                "url": "https://example.test/mcp",
            },
        ]))
        .unwrap(),
        disabled_tools: std::collections::BTreeMap::new(),
    };
    assert_eq!(
        Value::Object(codex_library_mcp_servers(&selection)),
        json!({
            "mcp_servers.sequential-thinking": {
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-sequential-thinking@2.2.1"],
                "startup_timeout_sec": 120,
            },
            "mcp_servers.remote": { "url": "https://example.test/mcp" },
        })
    );
}

// CodexAdapterV2.test.ts:187. The row without `hasT3Mcp` and the one with `false` are both `None`.
#[test]
fn selects_native_collaboration_modes_without_prompt_overrides() {
    let codex_input = [json!({ "type": "text", "text": "test" })];
    for t3_mcp in [None, Some(T3_TOOLS)] {
        for (mode, name) in [
            (ProviderInteractionMode::Plan, "plan"),
            (ProviderInteractionMode::Default, "default"),
        ] {
            for effort in [None, Some("high")] {
                let policy = ProviderAdapterV2RuntimePolicy {
                    interaction_mode: mode,
                    ..policy(RuntimeMode::FullAccess)
                };
                let options: Vec<_> = effort.map(|e| ("reasoningEffort", e)).into_iter().collect();
                let selection = selection(&options);
                let params = build_codex_turn_start_params(&CodexTurnStartInput {
                    t3_mcp,
                    ..input(&policy, &selection, &codex_input)
                })
                .unwrap();
                let mut settings = json!({ "model": "gpt-5.4" });
                if let Some(effort) = effort {
                    settings["reasoning_effort"] = json!(effort);
                }
                assert_eq!(
                    params["collaborationMode"],
                    json!({ "mode": name, "settings": settings })
                );
                assert_eq!(params.get("effort"), effort.map(|e| json!(e)).as_ref());
                assert_eq!(params["summary"], "auto");
                assert_eq!(params.get("additionalContext").is_some(), t3_mcp.is_some());
            }
        }
    }
}

// CodexAdapterV2.test.ts:223
#[test]
fn derives_concrete_turn_policies_from_every_runtime_mode() {
    let granular = json!({
        "granular": {
            "mcp_elicitations": true,
            "request_permissions": false,
            "rules": false,
            "sandbox_approval": false,
            "skill_approval": false,
        },
    });
    for (mode, approval, reviewer, sandbox) in [
        (
            RuntimeMode::ApprovalRequired,
            json!("untrusted"),
            "user",
            "readOnly",
        ),
        (
            RuntimeMode::AutoAcceptEdits,
            json!("on-request"),
            "user",
            "workspaceWrite",
        ),
        (
            RuntimeMode::Auto,
            json!("on-request"),
            "auto_review",
            "workspaceWrite",
        ),
        (
            RuntimeMode::FullAccess,
            granular,
            "user",
            "dangerFullAccess",
        ),
    ] {
        let params =
            build_codex_turn_start_params(&input(&policy(mode), &model_selection(), &[])).unwrap();
        assert_eq!(params["approvalPolicy"], approval);
        assert_eq!(params["approvalsReviewer"], reviewer);
        assert_eq!(params["sandboxPolicy"]["type"], sandbox);
    }
}

// CodexAdapterV2.test.ts:270
#[test]
fn grants_a_multi_folder_threads_other_folders_only_to_a_writable_sandbox() {
    let build = |runtime_mode: &str| {
        let policy: ProviderAdapterV2RuntimePolicy = serde_json::from_value(json!({
            "runtimeMode": runtime_mode,
            "interactionMode": "default",
            "cwd": "/work/app",
            "workspace": {
                "folders": [{ "name": "api", "path": "/work/api", "isGitRepository": true }],
                "extraRoots": ["/work/api"],
            },
        }))
        .unwrap();
        build_codex_turn_start_params(&input(&policy, &model_selection(), &[])).unwrap()
    };
    let writable = build("auto-accept-edits");
    assert_eq!(
        writable["sandboxPolicy"],
        json!({ "type": "workspaceWrite", "writableRoots": ["/work/api"] })
    );
    assert_eq!(
        build("approval-required")["sandboxPolicy"],
        json!({ "type": "readOnly" })
    );
    assert_eq!(
        build("full-access")["sandboxPolicy"],
        json!({ "type": "dangerFullAccess" })
    );
    assert_eq!(keys(&writable["additionalContext"]), ["t3_code_workspace"]);
    let instructions = writable["additionalContext"]["t3_code_workspace"]["value"]
        .as_str()
        .unwrap();
    assert!(instructions.contains("- api (Git repository): /work/api"));
}

#[test]
fn sends_the_standard_tier_when_no_tier_is_selected() {
    let unset = build_codex_turn_start_params(&input(
        &policy(RuntimeMode::FullAccess),
        &model_selection(),
        &[],
    ))
    .unwrap();
    assert_eq!(unset["serviceTier"], json!("default"));

    let chosen = selection(&[("serviceTier", "fast")]);
    let chosen =
        build_codex_turn_start_params(&input(&policy(RuntimeMode::FullAccess), &chosen, &[]))
            .unwrap();
    assert_eq!(chosen["serviceTier"], json!("fast"));

    let omitted = build_codex_turn_start_params(&CodexTurnStartInput {
        omit_service_tier: true,
        ..input(&policy(RuntimeMode::FullAccess), &model_selection(), &[])
    })
    .unwrap();
    assert!(omitted.get("serviceTier").is_none());
}

// CodexAdapterV2.test.ts:301
#[test]
fn sends_the_chosen_cyber_access_program_else_the_models_default() {
    let build = |chosen: Option<&str>, access: Option<Option<&str>>| {
        let options: Vec<_> = chosen
            .map(|value| ("cyberAccessProgram", value))
            .into_iter()
            .collect();
        let access = access.map(|default_program| CodexCyberAccess {
            default_program: default_program.map(str::to_owned),
        });
        let params = build_codex_turn_start_params(&CodexTurnStartInput {
            cyber_access: access.as_ref(),
            ..input(&policy(RuntimeMode::FullAccess), &selection(&options), &[])
        })
        .unwrap();
        params.get("cyberAccessProgram").cloned()
    };
    // Custom models offer no Cyber Access, so even an explicit choice is dropped.
    assert_eq!(build(None, None), None);
    assert_eq!(build(Some("daybreakBlue"), None), None);
    let daybreak = Some(Some("daybreakBlue"));
    assert_eq!(build(None, daybreak), Some(json!("daybreakBlue")));
    assert_eq!(build(Some("standard"), daybreak), Some(json!("standard")));
    // An unread config leaves no default, but an explicit Standard still goes.
    assert_eq!(build(None, Some(None)), None);
    assert_eq!(build(Some("standard"), Some(None)), Some(json!("standard")));
}

// CodexAdapterV2.test.ts:329
#[test]
fn falls_back_to_the_models_default_reasoning_effort_when_none_is_picked() {
    let model = |slug: &str, default: &str| ServerProviderModel {
        slug: slug.to_owned(),
        name: slug.to_owned(),
        short_name: None,
        sub_provider: None,
        aliases: None,
        badge: None,
        is_custom: false,
        is_default: None,
        is_legacy: None,
        supports_text_generation: None,
        capabilities: Some(json!({
            "optionDescriptors": [{
                "id": "reasoningEffort",
                "label": "Reasoning",
                "type": "select",
                "options": [{ "id": default, "label": default, "isDefault": true }],
                "currentValue": default,
            }],
        })),
    };
    let models = [model("gpt-5.4", "medium"), model("custom-model", "low")];
    let build = |selection: &ModelSelection, models: &[ServerProviderModel]| {
        build_codex_turn_start_params(&CodexTurnStartInput {
            models,
            ..input(&policy(RuntimeMode::FullAccess), selection, &[])
        })
        .unwrap()
    };

    let unselected = build(&model_selection(), &models);
    assert_eq!(unselected["effort"], "medium");
    assert_eq!(
        unselected["collaborationMode"]["settings"]["reasoning_effort"],
        "medium"
    );

    let selected = build(&selection(&[("reasoningEffort", "high")]), &models);
    assert_eq!(selected["effort"], "high");
    assert_eq!(
        selected["collaborationMode"]["settings"]["reasoning_effort"],
        "high"
    );

    let without_catalog = build(&model_selection(), &[]);
    assert!(without_catalog.get("effort").is_none());
}

// CodexAdapterV2.test.ts:329
#[test]
fn sends_mcp_app_model_context_as_untrusted_context() {
    let app_context = [ProviderAdapterV2AppContextEntry {
        key: "mcp_app_todos_list_todos_item-1".to_owned(),
        text: "Filtered to overdue".to_owned(),
        trusted: None,
    }];
    let build = |t3_mcp| {
        let params = build_codex_turn_start_params(&CodexTurnStartInput {
            t3_mcp,
            app_context: &app_context,
            ..input(&policy(RuntimeMode::FullAccess), &model_selection(), &[])
        })
        .unwrap();
        params["additionalContext"].clone()
    };
    let entry = json!({ "kind": "untrusted", "value": "Filtered to overdue" });
    assert_eq!(
        build(None),
        json!({ "mcp_app_todos_list_todos_item-1": entry })
    );
    let with_t3 = build(Some(T3_TOOLS));
    assert_eq!(with_t3["mcp_app_todos_list_todos_item-1"], entry);
    assert!(with_t3.get("t3_code_runtime").is_some());
}

/// No Node case: `normalizeCodexThreadLoadModelSelection` and `canReuseCodexContextUsage`.
#[test]
fn only_a_reasoning_effort_change_keeps_the_context_usage() {
    let low = selection(&[("reasoningEffort", "low"), ("serviceTier", "fast")]);
    let high = selection(&[("serviceTier", "fast"), ("reasoningEffort", "high")]);
    assert_eq!(
        normalize_codex_thread_load_model_selection(low.clone()),
        selection(&[("serviceTier", "fast")])
    );
    assert!(can_reuse_codex_context_usage(&low, &high));
    assert!(!can_reuse_codex_context_usage(&low, &model_selection()));
    assert_eq!(
        normalize_codex_thread_load_model_selection(selection(&[("reasoningEffort", "low")])),
        model_selection()
    );
}

/// No Node case: `decodeTurnApprovalPolicy` and `decodeTurnSandboxPolicy`.
#[test]
fn refuses_policies_the_app_server_schema_does_not_know() {
    let build = |approval: Option<Value>, sandbox: Option<Value>| {
        let policy = ProviderAdapterV2RuntimePolicy {
            approval_policy: approval,
            sandbox_policy: sandbox,
            ..policy(RuntimeMode::ApprovalRequired)
        };
        build_codex_turn_start_params(&input(&policy, &model_selection(), &[]))
    };
    let granular = json!({
        "granular": { "mcp_elicitations": true, "rules": false, "sandbox_approval": true },
    });
    for (approval, sent) in [
        (Value::Null, Value::Null),
        (json!("never"), json!("never")),
        (granular.clone(), granular),
    ] {
        assert_eq!(build(Some(approval), None).unwrap()["approvalPolicy"], sent);
    }
    for (sandbox, sent) in [
        (
            json!({ "type": "readOnly", "networkAccess": true, "unknown": 1 }),
            json!({ "type": "readOnly", "networkAccess": true }),
        ),
        (
            json!({ "type": "externalSandbox", "networkAccess": "enabled" }),
            json!({ "type": "externalSandbox", "networkAccess": "enabled" }),
        ),
        (
            json!({ "type": "workspaceWrite", "writableRoots": ["/w"], "excludeSlashTmp": true }),
            json!({ "type": "workspaceWrite", "writableRoots": ["/w"], "excludeSlashTmp": true }),
        ),
    ] {
        assert_eq!(build(None, Some(sandbox)).unwrap()["sandboxPolicy"], sent);
    }
    for approval in [
        json!("always"),
        json!({ "mode": "never" }),
        json!({ "granular": { "mcp_elicitations": true, "rules": false } }),
        json!({ "granular": { "mcp_elicitations": 1, "rules": false, "sandbox_approval": true } }),
    ] {
        assert!(build(Some(approval), None).is_err());
    }
    for sandbox in [
        json!("readOnly"),
        json!({ "type": "none" }),
        json!({ "type": "readOnly", "networkAccess": "enabled" }),
        json!({ "type": "externalSandbox", "networkAccess": true }),
        json!({ "type": "workspaceWrite", "writableRoots": [1] }),
        json!({ "type": "workspaceWrite", "writableRoots": null }),
    ] {
        assert!(build(None, Some(sandbox)).is_err());
    }
}
