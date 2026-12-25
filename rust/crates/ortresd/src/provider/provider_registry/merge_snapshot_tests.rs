//! `apps/server/src/provider/ProviderRegistry.test.ts`: the cases of `mergeProviderSnapshot`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::upsert_provider_workspace_snapshot;
use super::*;

fn merge(previous: &Value, next: &Value) -> Value {
    merge_provider_snapshot(Some(previous), next.clone(), false)
}

fn with(base: &Value, members: Value) -> Value {
    let mut value = base.clone();
    for (key, member) in members.as_object().unwrap() {
        value[key] = member.clone();
    }
    value
}

fn model(slug: &str, is_custom: bool) -> Value {
    json!({ "slug": slug, "name": slug, "isCustom": is_custom, "capabilities": null })
}

fn provider(driver: &str, models: Value) -> Value {
    json!({
        "instanceId": driver,
        "driver": driver,
        "status": "ready",
        "enabled": true,
        "installed": true,
        "auth": { "status": "authenticated" },
        "checkedAt": "2026-04-14T00:00:00.000Z",
        "version": "1.0.0",
        "models": models,
        "slashCommands": [],
        "skills": [],
    })
}

fn reasoning_model() -> Value {
    json!({
        "slug": "claude-opus-4-6",
        "name": "Opus 4.6",
        "isCustom": false,
        "capabilities": { "optionDescriptors": [
            {
                "id": "reasoning",
                "label": "Reasoning",
                "type": "select",
                "options": [{ "id": "high", "label": "High", "isDefault": true }],
                "currentValue": "high",
            },
            { "id": "fastMode", "label": "Fast Mode", "type": "boolean" },
            { "id": "thinking", "label": "Thinking", "type": "boolean" },
        ] },
    })
}

#[test]
fn takes_the_first_snapshot_as_it_is() {
    let first = provider("codex", json!([]));
    assert_eq!(merge_provider_snapshot(None, first.clone(), false), first);
}

// ProviderRegistry.test.ts:1060
#[test]
fn marks_folder_catalogs_pending_when_a_machine_refresh_changes_the_machine_models() {
    let machine = model("opencode/big-pickle", false);
    let project = model("uni/medium-gpt", false);
    let provider = provider("opencode", json!([machine]));
    let with_project = upsert_provider_workspace_snapshot(
        provider.clone(),
        "/project",
        &with(&provider, json!({ "workspaceModels": [machine, project] })),
    );
    let with_catalog = upsert_provider_workspace_snapshot(with_project, "/plain", &provider);

    let unchanged = merge(&with_catalog, &provider);
    let cwds: Vec<_> = list(&unchanged, "workspaceSnapshots")
        .iter()
        .map(|snapshot| &snapshot["cwd"])
        .collect();
    assert_eq!(cwds, ["/project", "/plain"]);
    // A machine health refresh must not read as a rescan, nor erase the last one.
    let rescanned_at = |at: &str| json!({ "workspaceRescannedAt": at });
    let rescanned = with(&with_catalog, rescanned_at("2026-03-25T00:01:00.000Z"));
    assert_eq!(
        merge(&rescanned, &provider)["workspaceRescannedAt"],
        "2026-03-25T00:01:00.000Z"
    );
    let later = with(&provider, rescanned_at("2026-03-25T00:02:00.000Z"));
    assert_eq!(
        merge(&rescanned, &later)["workspaceRescannedAt"],
        "2026-03-25T00:02:00.000Z"
    );
    assert_eq!(unchanged.get("workspaceRescannedAt"), None);

    let models = json!({ "models": [machine, model("opencode/new", false)] });
    let changed = merge(&with_catalog, &with(&provider, models));
    let snapshots = list(&changed, "workspaceSnapshots");
    assert_eq!(snapshots.len(), 2);
    assert_eq!(snapshots[0]["cwd"], "/project");
    assert_eq!(snapshots[0]["models"], json!([machine, project]));
    assert_eq!(snapshots[0]["modelsPending"], true);
    // Its folder may define a model the machine catalog just dropped.
    assert_eq!(snapshots[1]["cwd"], "/plain");
    assert_eq!(snapshots[1].get("models"), None);
    assert_eq!(snapshots[1]["modelsPending"], true);
}

// ProviderRegistry.test.ts:1265
#[test]
fn preserves_previously_discovered_provider_models_when_a_refresh_returns_none() {
    let previous = with(
        &provider("cursor", json!([reasoning_model()])),
        json!({
            "slashCommands": [{ "name": "review", "description": "Review changes" }],
            "skills": [{ "name": "typescript", "path": "/skills/SKILL.md", "enabled": true }],
        }),
    );
    let refreshed = with(
        &previous,
        json!({ "status": "warning", "models": [], "slashCommands": [], "skills": [] }),
    );
    let merged = merge(&previous, &refreshed);
    assert_eq!(merged["models"], previous["models"]);
    assert_eq!(merged["slashCommands"], json!([]));
    assert_eq!(merged["skills"], json!([]));
}

// ProviderRegistry.test.ts:1324
#[test]
fn does_not_bring_back_models_the_installed_cli_is_too_old_to_run() {
    let old = model("claude-old", false);
    let pending = with(
        &provider("claudeAgent", json!([old, model("claude-next", false)])),
        json!({
            "status": "warning",
            "installed": false,
            "auth": { "status": "unknown" },
            "version": null,
        }),
    );
    let probed = with(
        &provider("claudeAgent", json!([old])),
        json!({ "updateRequiredModels": [
            { "slug": "claude-next", "name": "Next", "minVersion": "1.1.0" },
        ] }),
    );
    assert_eq!(merge(&pending, &probed)["models"], json!([old]));
}

// ProviderRegistry.test.ts:1357
#[test]
fn does_not_bring_back_models_on_a_sub_provider_that_is_now_unavailable() {
    let sub_model =
        |slug: &str, sub: &str| with(&model(slug, false), json!({ "subProvider": sub }));
    let gateway = sub_model("gateway:a", "Gateway");
    let previous = with(
        &provider("fx", json!([gateway, sub_model("codex:b", "Codex")])),
        json!({ "subProviders": [{ "name": "Gateway" }, { "name": "Codex" }] }),
    );
    let refreshed = with(
        &previous,
        json!({
            "status": "warning",
            "models": [],
            "subProviders": [
                { "name": "Gateway" },
                { "name": "Codex", "unavailableReason": "Signed out." },
            ],
        }),
    );
    assert_eq!(merge(&previous, &refreshed)["models"], json!([gateway]));
}

// ProviderRegistry.test.ts:1392
#[test]
fn retains_acp_registry_models_while_discovery_has_not_completed() {
    let found = model("gpt-5.6-sol", false);
    let fallback = model("default", false);
    let previous = provider("acpRegistry", json!([found]));
    let checking = with(
        &previous,
        json!({
            "auth": { "status": "unknown" },
            "message": "Checking ACP authentication, models, and commands in the background...",
            "models": [fallback],
        }),
    );
    let confirmed = with(&checking, json!({ "auth": { "status": "authenticated" } }));
    let failed = with(
        &checking,
        json!({ "status": "warning", "message": "ACP discovery failed." }),
    );
    for next in [checking, confirmed, failed] {
        assert_eq!(merge(&previous, &next)["models"], json!([fallback, found]));
    }
}

// ProviderRegistry.test.ts:1446
#[test]
fn drops_models_a_completed_listing_no_longer_returns() {
    for (driver, failed_status) in [
        ("grok", "warning"),
        ("cursor", "error"),
        ("muse", "error"),
        ("fx", "warning"),
    ] {
        let current = model("current-model", false);
        let previous = provider(driver, json!([current, model("retired-model", false)]));
        let refreshed = with(&previous, json!({ "models": [current] }));
        let failed = with(&refreshed, json!({ "status": failed_status }));
        assert_eq!(merge(&previous, &refreshed)["models"], json!([current]));
        assert_eq!(merge(&previous, &failed)["models"], previous["models"]);
    }
}

// ProviderRegistry.test.ts:1488
#[test]
fn marks_a_ready_catalog_retained_for_one_failed_check() {
    let ready = provider("codex", json!([model("gpt-5.5", false)]));
    let failed = with(
        &ready,
        json!({
            "status": "error",
            "auth": { "status": "unknown" },
            "checkedAt": "2026-10-30T00:01:00.000Z",
            "models": [],
        }),
    );
    let retained =
        |previous: &Value, next: &Value| merge(previous, next).get("modelsRetained").cloned();

    let failed_once = merge(&ready, &failed);
    assert_eq!(failed_once["models"], ready["models"]);
    assert_eq!(failed_once["modelsRetained"], true);
    assert_eq!(retained(&failed_once, &failed), Some(json!(true)));
    let failed_later = with(&failed, json!({ "checkedAt": "2026-10-30T00:02:00.000Z" }));
    assert_eq!(retained(&failed_once, &failed_later), None);
    assert_eq!(retained(&failed_once, &ready), None);
    let custom_only = with(&ready, json!({ "models": [model("bailian", true)] }));
    let failed_custom = with(&failed, json!({ "models": custom_only["models"] }));
    assert_eq!(retained(&custom_only, &failed_custom), Some(json!(true)));
    let uninstalled = with(&failed, json!({ "installed": false }));
    assert_eq!(retained(&ready, &uninstalled), None);
    let signed_out = with(&failed, json!({ "auth": { "status": "unauthenticated" } }));
    assert_eq!(retained(&ready, &signed_out), None);
}

// ProviderRegistry.test.ts:1540
#[test]
fn keeps_models_a_ready_probe_can_omit() {
    for driver in ["kiro", "claudeAgent"] {
        let built_in = model("built-in-model", false);
        let previous = provider(driver, json!([built_in, model("listed-model", false)]));
        let partial = with(&previous, json!({ "models": [built_in] }));
        assert_eq!(merge(&previous, &partial)["models"], previous["models"]);
    }
}

// ProviderRegistry.test.ts:1572
#[test]
fn replaces_the_catalog_on_a_version_change_or_replace_catalog_and_reconciles_custom_models() {
    for driver in ["kiro", "claudeAgent"] {
        let previous = provider(
            driver,
            json!([
                model("old-built-in", false),
                model("removed-model", false),
                model("old-built-in", true),
                model("removed-model", true),
            ]),
        );
        let new_built_in = with(
            &model("new-built-in", false),
            json!({ "aliases": ["old-built-in"] }),
        );
        let same_version = with(
            &previous,
            json!({ "models": [new_built_in, model("removed-model", true)] }),
        );
        let upgraded = with(&same_version, json!({ "version": "2.0.0" }));
        for merged in [
            merge(&previous, &upgraded),
            merge_provider_snapshot(Some(&previous), same_version, true),
        ] {
            let summary: Vec<_> = list(&merged, "models")
                .iter()
                .map(|model| {
                    json!([
                        model["slug"],
                        model["isCustom"],
                        model.get("unavailableReason").is_some(),
                    ])
                })
                .collect();
            assert_eq!(
                json!(summary),
                json!([
                    ["new-built-in", false, false],
                    ["removed-model", true, true],
                ])
            );
        }
    }
}

// ProviderRegistry.test.ts:1624
#[test]
fn retains_stale_open_code_models_when_a_refresh_fails_or_lists_none() {
    let previous = with(
        &provider(
            "opencode",
            json!([with(
                &model("github/gpt-5", false),
                json!({ "subProvider": "GitHub" })
            )]),
        ),
        json!({
            "slashCommands": [{ "name": "review", "description": "Review changes" }],
            "skills": [{ "name": "typescript", "path": "/skills/SKILL.md", "enabled": true }],
        }),
    );
    let failed = with(
        &previous,
        json!({
            "status": "error",
            "auth": { "status": "unknown" },
            "models": [],
            "message": "Failed to refresh OpenCode models.",
        }),
    );
    let empty_catalog = with(
        &failed,
        json!({
            "status": "warning",
            "message": "OpenCode 2 is running, but it did not list any models yet.",
            "slashCommands": [],
            "skills": [],
        }),
    );
    for next in [failed, empty_catalog] {
        let merged = merge(&previous, &next);
        for key in ["models", "slashCommands", "skills"] {
            assert_eq!(merged[key], previous[key], "{key}");
        }
    }
}

struct Pi {
    cached: Value,
    refreshed: Value,
    pending: Value,
    failed: Value,
}

fn pi() -> Pi {
    let default = model("default", false);
    let current = model("openai/gpt-6.1-sol", false);
    let removed = model("openrouter/google/gemini-2.5-pro", false);
    let custom = model("custom-model", true);
    let cached = provider(
        "pi",
        json!([default, current, removed, model("removed-custom", true)]),
    );
    let refreshed = with(&cached, json!({ "models": [default, current, custom] }));
    let pending = with(
        &cached,
        json!({
            "status": "warning",
            "version": null,
            "auth": { "status": "unknown" },
            "models": [default, custom],
        }),
    );
    let failed = with(
        &pending,
        json!({
            "status": "ready",
            "version": "1.0.0",
            "message": "Pi is available, but Ortres could not refresh its models and commands.",
        }),
    );
    Pi {
        cached,
        refreshed,
        pending,
        failed,
    }
}

// ProviderRegistry.test.ts:1754
#[test]
fn retains_pi_inventories_during_incomplete_probes_without_restoring_removed_custom_models() {
    let pi = pi();
    let uninstalled = with(&pi.pending, json!({ "installed": false }));
    let errored = with(&pi.failed, json!({ "status": "error" }));
    for next in [pi.pending, uninstalled, pi.failed, errored] {
        assert_eq!(
            merge(&pi.cached, &next)["models"],
            json!([
                model("default", false),
                model("custom-model", true),
                model("openai/gpt-6.1-sol", false),
                model("openrouter/google/gemini-2.5-pro", false),
            ])
        );
    }
}

// ProviderRegistry.test.ts:1770
#[test]
fn does_not_restore_disconnected_pi_models_after_a_later_discovery_failure() {
    let pi = pi();
    let after_removal = merge(&pi.cached, &pi.refreshed);
    assert_eq!(
        merge(&after_removal, &pi.failed)["models"],
        json!([
            model("default", false),
            model("custom-model", true),
            model("openai/gpt-6.1-sol", false),
        ])
    );
}

// ProviderRegistry.test.ts:2308
#[test]
fn clears_antigravity_models_after_sign_out_disable_uninstall_or_an_empty_refresh() {
    let previous = provider(
        "antigravity",
        json!([
            model("gemini-3.1-pro-high", false),
            model("gemini-3-flash", false)
        ]),
    );
    let empty = with(&previous, json!({ "models": [] }));
    let failed = with(
        &empty,
        json!({ "status": "error", "auth": { "status": "unknown" } }),
    );
    for members in [
        json!({ "status": "warning", "auth": { "status": "unauthenticated" } }),
        json!({ "status": "error", "auth": { "status": "unauthenticated" } }),
        json!({ "status": "disabled", "enabled": false }),
        json!({ "status": "error", "enabled": false }),
        json!({ "status": "error", "installed": false, "auth": { "status": "unknown" } }),
        json!({}),
    ] {
        let after_removal = merge(&previous, &with(&empty, members));
        assert_eq!(after_removal["models"], json!([]));
        assert_eq!(merge(&after_removal, &failed)["models"], json!([]));
    }
}

fn signed_in() -> Value {
    with(
        &provider(
            "antigravity",
            json!([model("gemini-3.7-flash-high", false)]),
        ),
        json!({
            "auth": { "status": "authenticated", "type": "oauth-personal", "label": "Google account" },
            "slashCommands": [{ "name": "plan" }],
        }),
    )
}

fn restart_probe() -> Value {
    with(
        &signed_in(),
        json!({
            "status": "warning",
            "auth": { "status": "unknown" },
            "checkedAt": "2026-09-05T00:01:00.000Z",
            "message": "Antigravity is installed. Google account access is not checked yet.",
            "models": [],
        }),
    )
}

// ProviderRegistry.test.ts:2369
#[test]
fn keeps_the_saved_google_account_through_restart_health_checks() {
    let (signed_in, probe) = (signed_in(), restart_probe());
    let merged = merge(&signed_in, &probe);
    let mut expected = with(
        &probe,
        json!({ "status": "ready", "auth": signed_in["auth"], "models": signed_in["models"] }),
    );
    expected.as_object_mut().unwrap().remove("message");
    assert_eq!(merged, expected);
    assert_eq!(merge(&merged, &probe), merged);
}

// ProviderRegistry.test.ts:2385
#[test]
fn does_not_invent_an_account_after_sign_out_disable_uninstall_or_for_other_providers() {
    let (signed_in, probe) = (signed_in(), restart_probe());
    for members in [
        json!({ "auth": { "status": "unauthenticated" } }),
        json!({ "status": "disabled", "enabled": false }),
        json!({ "status": "error", "installed": false }),
        json!({ "driver": "codex" }),
        json!({ "auth": { "status": "unknown", "type": "gemini-api-key" } }),
    ] {
        let next = with(&probe, members);
        let merged = merge(&signed_in, &next);
        for key in ["auth", "status", "message"] {
            assert_eq!(merged[key], next[key], "{key}");
        }
    }
    let unknown = json!({ "status": "unknown" });
    let never_signed_in = with(&signed_in, json!({ "auth": unknown }));
    assert_eq!(merge(&never_signed_in, &probe)["auth"], unknown);
    let other_driver = with(&signed_in, json!({ "driver": "codex" }));
    assert_eq!(merge(&other_driver, &probe)["auth"]["status"], "unknown");
    let same_type = json!({ "auth": { "status": "unknown", "type": "oauth-personal" } });
    assert_eq!(
        merge(&signed_in, &with(&probe, same_type))["auth"],
        signed_in["auth"]
    );
}

// ProviderRegistry.test.ts:2422
#[test]
fn keeps_scanned_folders_through_health_checks_until_antigravity_cannot_run() {
    let signed_in = signed_in();
    let mut scanned = signed_in.clone();
    for cwd in ["/project", "/plain"] {
        let skills = json!({ "skills": [
            { "name": "review", "path": format!("{cwd}/SKILL.md"), "enabled": true },
        ] });
        scanned = upsert_provider_workspace_snapshot(scanned, cwd, &with(&signed_in, skills));
    }
    let folders = |next: &Value, snapshots: Value| {
        let next = with(next, json!({ "workspaceSnapshots": snapshots }));
        merge(&scanned, &next)["workspaceSnapshots"].clone()
    };
    let health_check = with(
        &signed_in,
        json!({ "checkedAt": "2026-09-05T00:01:00.000Z" }),
    );
    let probe = restart_probe();
    let uninstalled = with(&probe, json!({ "installed": false, "version": null }));
    for next in [&health_check, &probe, &uninstalled] {
        assert_eq!(folders(next, json!([])), scanned["workspaceSnapshots"]);
    }
    let session_folder = json!({
        "cwd": "/project",
        "checkedAt": health_check["checkedAt"],
        "slashCommands": [{ "name": "swarm" }],
        "skills": [],
    });
    assert_eq!(
        folders(&health_check, json!([session_folder])),
        json!([scanned["workspaceSnapshots"][1], session_folder])
    );
    for members in [
        json!({ "auth": { "status": "unauthenticated" } }),
        json!({ "status": "disabled", "enabled": false }),
        json!({ "status": "error", "installed": false }),
    ] {
        assert_eq!(folders(&with(&health_check, members), json!([])), json!([]));
    }
}

// ProviderRegistry.test.ts:2472
#[test]
fn fills_missing_capabilities_from_the_previous_provider_snapshot() {
    let previous = provider("cursor", json!([reasoning_model()]));
    let bare = with(
        &reasoning_model(),
        json!({ "capabilities": { "optionDescriptors": [] } }),
    );
    let refreshed = with(&previous, json!({ "models": [bare] }));
    assert_eq!(merge(&previous, &refreshed)["models"], previous["models"]);
}
