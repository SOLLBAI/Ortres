//! `apps/server/src/provider/ProviderRegistry.test.ts`: the cases that run on lines 1–359. The
//! rest call `mergeProviderSnapshot` or build the registry, which other parts port.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;

fn snapshot(cwd_snapshot: &Value, index: usize) -> &Value {
    &cwd_snapshot["workspaceSnapshots"][index]
}

fn with(base: &Value, members: Value) -> Value {
    let mut value = base.clone();
    for (key, member) in members.as_object().unwrap() {
        value[key] = member.clone();
    }
    value
}

fn without(base: &Value, key: &str) -> Value {
    let mut value = base.clone();
    value.as_object_mut().unwrap().remove(key);
    value
}

// ProviderRegistry.test.ts:1133
#[test]
fn stores_workspace_skills_commands_and_options_without_changing_machine_metadata() {
    let provider = json!({
        "instanceId": "codex",
        "driver": "codex",
        "status": "ready",
        "enabled": true,
        "installed": true,
        "auth": { "status": "authenticated" },
        "checkedAt": "2026-03-25T00:00:00.000Z",
        "version": "1.0.0",
        "models": [],
        "slashCommands": [{ "name": "global" }],
        "skills": [{ "name": "global", "path": "/global/SKILL.md", "enabled": true }],
    });
    let project_models = json!([
        { "slug": "project-model", "name": "Project Model", "isCustom": false, "capabilities": null },
    ]);
    let descriptors = json!([{
        "id": "agent",
        "label": "Agent",
        "type": "select",
        "options": [{ "id": "readonly", "label": "Readonly" }],
    }]);
    let scoped = with(
        &provider,
        json!({
            "checkedAt": "2026-03-25T00:01:00.000Z",
            "slashCommands": [{ "name": "project" }],
            "skills": [{ "name": "project", "path": "/project/SKILL.md", "enabled": true }],
            "workspaceModels": project_models,
            "optionDescriptors": descriptors,
        }),
    );
    let compact = json!({ "name": "compact", "description": "Compact the conversation" });

    let result = upsert_provider_workspace_snapshot(provider.clone(), "/project", &scoped);
    assert_eq!(result["slashCommands"], provider["slashCommands"]);
    assert_eq!(result["skills"], provider["skills"]);
    assert_eq!(result["models"], provider["models"]);
    assert_eq!(
        result["workspaceSnapshots"],
        json!([{
            "cwd": "/project",
            "checkedAt": scoped["checkedAt"],
            "slashCommands": scoped["slashCommands"],
            "skills": scoped["skills"],
            "optionDescriptors": descriptors,
            "models": project_models,
        }])
    );

    let pending = with(
        &scoped,
        json!({
            "slashCommands": [compact],
            "slashCommandsPending": true,
            "workspaceModelsPending": true,
        }),
    );
    let partial = upsert_provider_workspace_snapshot(result, "/project", &pending);
    assert_eq!(
        snapshot(&partial, 0)["slashCommands"],
        json!([{ "name": "project" }])
    );
    assert_eq!(snapshot(&partial, 0)["slashCommandsPending"], true);
    assert_eq!(snapshot(&partial, 0)["models"], project_models);
    assert_eq!(snapshot(&partial, 0)["modelsPending"], true);
    let other = upsert_provider_workspace_snapshot(partial.clone(), "/other-project", &pending);
    assert_eq!(snapshot(&other, 1)["slashCommands"], json!([compact]));
    let recovered = upsert_provider_workspace_snapshot(
        partial,
        "/project",
        &with(
            &scoped,
            json!({ "slashCommands": [compact, { "name": "replacement" }] }),
        ),
    );
    assert_eq!(
        snapshot(&recovered, 0)["slashCommands"],
        json!([compact, { "name": "replacement" }])
    );
    assert_eq!(snapshot(&recovered, 0).get("slashCommandsPending"), None);
    assert_eq!(snapshot(&recovered, 0)["models"], project_models);
    assert_eq!(snapshot(&recovered, 0).get("modelsPending"), None);
    let without_models = upsert_provider_workspace_snapshot(
        recovered.clone(),
        "/project",
        &without(&scoped, "workspaceModels"),
    );
    assert_eq!(snapshot(&without_models, 0).get("models"), None);

    let failed = without(&scoped, "optionDescriptors");
    let first_failure = upsert_provider_workspace_snapshot(provider, "/project", &failed);
    assert_eq!(snapshot(&first_failure, 0).get("optionDescriptors"), None);
    let failed_other =
        upsert_provider_workspace_snapshot(recovered.clone(), "/other-project", &failed);
    assert_eq!(snapshot(&failed_other, 1).get("optionDescriptors"), None);

    let emptied = with(&descriptors[0], json!({ "options": [] }));
    for cleared_descriptors in [json!([]), json!([emptied])] {
        let cleared = upsert_provider_workspace_snapshot(
            recovered.clone(),
            "/project",
            &with(&scoped, json!({ "optionDescriptors": cleared_descriptors })),
        );
        assert_eq!(
            snapshot(&cleared, 0)["optionDescriptors"],
            cleared_descriptors
        );
    }

    let failed_refresh = upsert_provider_workspace_snapshot(failed_other, "/project", &failed);
    assert_eq!(
        snapshot(&failed_refresh, 1)["optionDescriptors"],
        descriptors
    );
}

fn model(slug: &str, custom: bool) -> Value {
    json!({ "slug": slug, "name": slug, "isCustom": custom, "capabilities": null })
}

fn provider(driver: &str, status: &str) -> Value {
    json!({
        "driver": driver,
        "status": status,
        "enabled": true,
        "installed": true,
        "auth": { "status": "authenticated" },
    })
}

#[test]
fn a_listing_that_found_nothing_keeps_the_built_in_models() {
    let previous = [model("a", false), model("mine", true)];
    let merged = merge_provider_models(&provider("cursor", "error"), &previous, &[], false);
    assert_eq!(merged, [model("a", false)]);
    let replaced = merge_provider_models(&provider("cursor", "error"), &previous, &[], true);
    assert_eq!(replaced, Vec::<Value>::new());
}

#[test]
fn a_ready_listing_flags_custom_models_that_were_removed() {
    let previous = [model("old", false), model("new-alias", true)];
    let mut current = model("new", false);
    current["aliases"] = json!(["new-alias"]);
    let merged = merge_provider_models(
        &provider("cursor", "ready"),
        &previous,
        &[
            current.clone(),
            model("old", true),
            model("new-alias", true),
        ],
        false,
    );
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0], current);
    assert_eq!(
        merged[1]["unavailableReason"],
        "Model \"old\" is no longer offered by this provider. Choose a current model or update your custom models in Provider settings."
    );
}

#[test]
fn keeps_capabilities_an_unprobed_model_had() {
    let mut previous = model("a", false);
    previous["capabilities"] = json!({ "optionDescriptors": [{ "id": "effort" }] });
    let merged = merge_provider_models(
        &provider("cursor", "ready"),
        std::slice::from_ref(&previous),
        &[model("a", false)],
        false,
    );
    assert_eq!(merged, [previous]);
}

#[test]
fn says_which_probes_can_lack_models() {
    let pending_antigravity = with(
        &provider("antigravity", "warning"),
        json!({ "auth": { "status": "unknown" } }),
    );
    for (snapshot, retains) in [
        (provider("kiro", "ready"), true),
        (provider("claudeAgent", "ready"), true),
        (provider("codex", "ready"), false),
        (provider("codex", "warning"), true),
        (provider("opencode", "warning"), true),
        (provider("antigravity", "warning"), false),
        (pending_antigravity, true),
        (provider("cursor", "ready"), false),
        (provider("acpRegistry", "ready"), true),
        (provider("pi", "warning"), false),
    ] {
        assert_eq!(
            should_retain_missing_provider_models(&snapshot),
            retains,
            "{snapshot}"
        );
    }
}
