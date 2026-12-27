#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

fn refused<T>(decoded: Decoded<T>) -> &'static str {
    decoded.err().expect("refused").field
}

fn launch(extra: Value) -> Decoded<ThreadLaunchParams> {
    let mut arguments = json!({ "title": "t" });
    for (key, value) in extra.as_object().expect("object") {
        arguments[key.as_str()] = value.clone();
    }
    thread_launch_params(&arguments)
}

fn update(extra: Value) -> Decoded<ProjectUpdateParams> {
    let mut arguments = json!({ "projectId": "p" });
    for (key, value) in extra.as_object().expect("object") {
        arguments[key.as_str()] = value.clone();
    }
    project_update_params(&arguments)
}

#[test]
fn lists_the_toolkit_in_its_order() {
    assert_eq!(
        PROJECT_TOOLKIT,
        [
            "t3_thread_launch",
            "t3_agent_profiles",
            "t3_project_list",
            "t3_project_read",
            "t3_project_create",
            "t3_project_update",
            "t3_project_delete",
            "t3_project_clone",
        ]
    );
}

#[test]
fn every_tool_is_in_the_catalog_with_the_annotations_of_the_toolkit() {
    // (name, title, read-only, destructive, idempotent); every one is open-world.
    let expected = [
        ("t3_thread_launch", None, false, true, false),
        (
            "t3_agent_profiles",
            Some("List agent profiles"),
            true,
            false,
            true,
        ),
        ("t3_project_list", None, true, false, false),
        ("t3_project_read", None, true, false, false),
        ("t3_project_create", None, false, true, false),
        ("t3_project_update", None, false, true, false),
        ("t3_project_delete", None, false, true, false),
        ("t3_project_clone", None, false, true, false),
    ];
    for (name, title, read_only, destructive, idempotent) in expected {
        let annotations = &project_tool(name).expect(name)["annotations"];
        assert_eq!(annotations["title"].as_str(), title, "{name}");
        assert_eq!(annotations["readOnlyHint"], json!(read_only), "{name}");
        assert_eq!(annotations["destructiveHint"], json!(destructive), "{name}");
        assert_eq!(annotations["idempotentHint"], json!(idempotent), "{name}");
        assert_eq!(annotations["openWorldHint"], json!(true), "{name}");
    }
    assert!(project_tool("delegate_task").is_none());
}

#[test]
fn unknown_keys_are_ignored_and_the_arguments_must_be_an_object() {
    assert_eq!(
        project_read_params(&json!({ "projectId": " p ", "surprise": 1 })),
        Ok(ProjectReadParams {
            environment_id: None,
            project_id: "p".to_owned(),
        })
    );
    assert_eq!(refused(project_read_params(&json!([]))), "parameters");
    assert_eq!(refused(project_read_params(&json!({}))), "projectId");
}

#[test]
fn an_optional_field_refuses_null_and_a_blank_string() {
    for environment in [json!(null), json!("  "), json!(1)] {
        let arguments = json!({ "environmentId": environment });
        assert_eq!(refused(project_list_params(&arguments)), "environmentId");
    }
}

#[test]
fn a_page_limit_is_clamped_and_a_cursor_is_a_non_negative_integer() {
    let decoded = project_list_params(&json!({ "cursor": 0, "limit": 500 })).expect("decoded");
    assert_eq!((decoded.cursor, decoded.limit), (Some(0), Some(100)));
    for limit in [json!(0), json!(-1), json!(1.5), json!("1")] {
        let arguments = json!({ "limit": limit });
        assert_eq!(refused(project_list_params(&arguments)), "limit");
    }
    for cursor in [json!(-1), json!(0.5), json!(null)] {
        let arguments = json!({ "cursor": cursor });
        assert_eq!(refused(project_list_params(&arguments)), "cursor");
    }
}

#[test]
fn a_message_and_the_attachments_are_bounded() {
    let longest = "a".repeat(120_000);
    assert!(launch(json!({ "message": longest })).is_ok());
    // Two UTF-16 units each.
    let too_long = "😀".repeat(60_001);
    assert_eq!(refused(launch(json!({ "message": too_long }))), "message");
    let file = json!({
        "type": "file", "id": "file-1", "name": "a.txt", "mimeType": "text/plain", "sizeBytes": 1,
    });
    assert!(launch(json!({ "attachments": vec![file.clone(); 8] })).is_ok());
    assert_eq!(
        refused(launch(json!({ "attachments": vec![file; 9] }))),
        "attachments"
    );
}

#[test]
fn an_output_schema_is_an_object_and_a_request_id_is_bounded() {
    assert!(launch(json!({ "outputSchema": { "type": "object" } })).is_ok());
    for schema in [json!([]), json!("object"), json!(null)] {
        assert_eq!(
            refused(launch(json!({ "outputSchema": schema }))),
            "outputSchema"
        );
    }
    let longest = "k".repeat(256);
    let decoded = launch(json!({ "clientRequestId": format!(" {longest} ") })).expect("decoded");
    assert_eq!(decoded.client_request_id, Some(longest));
    assert_eq!(
        refused(launch(json!({ "clientRequestId": "k".repeat(257) }))),
        "clientRequestId"
    );
}

#[test]
fn a_launch_reads_its_modes_model_and_workspace() {
    let decoded = launch(json!({
        "runtimeMode": "auto-accept-edits",
        "interactionMode": "plan",
        "modelSelection": { "provider": "codex", "model": " m " },
        "workspaceStrategy": {
            "type": "worktree", "baseRef": " origin/main\n", "startFromOrigin": true,
        },
        "delegatedFrom": { "environmentId": "e", "threadId": "t", "title": " x " },
        "workflowRun": { "environmentId": "e", "runId": "r", "workflow": "w", "step": "s" },
    }))
    .expect("decoded");
    assert_eq!(decoded.runtime_mode, Some(RuntimeMode::AutoAcceptEdits));
    assert_eq!(
        decoded.interaction_mode,
        Some(ProviderInteractionMode::Plan)
    );
    let model = decoded.model_selection.expect("model");
    assert_eq!(
        (model.instance_id.as_str(), model.model.as_str()),
        ("codex", "m")
    );
    assert_eq!(
        decoded.workspace_strategy,
        Some(WorkspaceStrategy::Worktree {
            base_ref: "origin/main".to_owned(),
            branch: None,
            start_from_origin: Some(true),
            repositories: None,
        })
    );
    assert_eq!(decoded.delegated_from.expect("from").title, " x ");
    assert_eq!(decoded.workflow_run.expect("run").step, "s");
    for (field, value) in [
        ("runtimeMode", json!("yolo")),
        ("interactionMode", json!("ask")),
        ("modelSelection", json!({ "model": "m" })),
        ("workspaceStrategy", json!({ "type": "worktree" })),
        ("agentProfile", json!("Not An Id")),
    ] {
        let mut arguments = json!({ "title": "t" });
        arguments[field] = value;
        assert_eq!(refused(thread_launch_params(&arguments)), field);
    }
}

#[test]
fn an_update_keeps_an_omitted_field_apart_from_a_null_one() {
    let untouched = update(json!({})).expect("decoded").input;
    assert_eq!(untouched.default_model_selection, None);
    assert_eq!(untouched.project_icon, None);
    assert_eq!(untouched.favicon_path, None);
    assert_eq!(untouched.default_thread_env_mode, None);
    let cleared = update(json!({
        "defaultModelSelection": null,
        "projectIcon": null,
        "faviconPath": null,
        "defaultThreadEnvMode": null,
    }))
    .expect("decoded")
    .input;
    assert_eq!(cleared.default_model_selection, Some(None));
    assert_eq!(cleared.project_icon, Some(None));
    assert_eq!(cleared.favicon_path, Some(None));
    assert_eq!(cleared.default_thread_env_mode, Some(None));
    assert_eq!(refused(update(json!({ "title": null }))), "title");
    assert_eq!(refused(update(json!({ "scripts": null }))), "scripts");
}

#[test]
fn an_update_checks_icons_and_added_folders() {
    let decoded = update(json!({
        "projectIcon": { "kind": "monogram", "text": "Đ1", "color": "rose" },
        "trackedFolders": [{ "path": "/a", "name": "a", "discovered": true }],
    }))
    .expect("decoded")
    .input;
    assert_eq!(
        decoded.project_icon,
        Some(Some(ProjectIconOverride::Monogram {
            text: "Đ1".to_owned(),
            color: "rose".to_owned(),
        }))
    );
    assert_eq!(
        decoded.tracked_folders.expect("folders")[0].discovered,
        None
    );
    for icon in [
        json!({ "kind": "lucide", "name": "A b", "color": "rose" }),
        json!({ "kind": "lucide", "name": "code", "color": "black" }),
        json!({ "kind": "monogram", "text": "-", "color": "rose" }),
        json!({ "kind": "picture" }),
    ] {
        assert_eq!(
            refused(update(json!({ "projectIcon": icon }))),
            "projectIcon"
        );
    }
    let folders = vec![json!({ "path": "/a", "name": "a" }); 129];
    assert_eq!(
        refused(update(json!({ "trackedFolders": folders }))),
        "trackedFolders"
    );
}

#[test]
fn a_delete_takes_force_only_as_a_boolean() {
    let decoded = project_delete_params(&json!({ "projectId": "p" })).expect("decoded");
    assert_eq!(decoded.input.force, None);
    assert_eq!(
        refused(project_delete_params(
            &json!({ "projectId": "p", "force": null })
        )),
        "force"
    );
}

#[test]
fn a_create_may_leave_the_folder_out_and_a_clone_may_not() {
    let created = project_create_params(&json!({ "title": "App" })).expect("decoded");
    assert_eq!(created.workspace_root, None);
    let cloned = project_clone_params(&json!({ "destinationPath": "/d", "protocol": "ssh" }))
        .expect("decoded")
        .input;
    assert_eq!(cloned.destination_path, "/d");
    assert_eq!(cloned.protocol, Some(SourceControlCloneProtocol::Ssh));
    assert_eq!(refused(project_clone_params(&json!({}))), "destinationPath");
}

#[test]
fn successes_leave_out_what_is_absent() {
    let success = ThreadLaunchSuccess {
        thread_id: "t".to_owned(),
        link: None,
        project_id: "p".to_owned(),
        model_selection: ModelSelection {
            instance_id: "codex".to_owned(),
            model: "m".to_owned(),
            options: None,
        },
        run_id: None,
        status: None,
    };
    assert_eq!(
        serde_json::to_string(&success).unwrap(),
        r#"{"threadId":"t","projectId":"p","modelSelection":{"instanceId":"codex","model":"m"},"runId":null,"status":null}"#
    );
}
