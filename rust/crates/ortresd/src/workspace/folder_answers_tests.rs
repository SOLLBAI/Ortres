use ortres_store::project_store::apply_project_event;
use pretty_assertions::assert_eq;

use super::*;
use crate::project::project_service::test_fixture::{database, native, temp_directory};

/// What a Node server answered to `tag`, with `root` for its folder.
fn recorded(tag: &str, root: &str) -> Vec<Value> {
    let recorded = include_str!("../../../../fixtures/golden/folder_refusals/node.json");
    let mut recorded: Value = serde_json::from_str(recorded).unwrap();
    here(&mut recorded, root);
    let cases = recorded.as_array().unwrap().iter();
    cases.filter(|case| case["tag"] == tag).cloned().collect()
}

fn here(value: &mut Value, root: &str) {
    match value {
        Value::String(text) if text.contains("<tmp>") => {
            *text = native(text.replace('\\', "/").replace("<tmp>", root));
        }
        Value::Array(items) => items.iter_mut().for_each(|item| here(item, root)),
        Value::Object(fields) => fields.values_mut().for_each(|field| here(field, root)),
        _ => {}
    }
}

fn assert_answer(case: &Value, answer: Result<Value, Failure>) {
    let exit = &case["exit"];
    match answer {
        Ok(answer) => assert_eq!(answer, exit["value"], "{case}"),
        Err(Failure::Fail(error)) => assert_eq!(error, exit["cause"][0]["error"], "{case}"),
        Err(Failure::Die(defect)) => panic!("{case} died: {defect}"),
    }
}

/// The folder and the project that the recorder made.
fn project(root: &str) -> Connection {
    let project = native(format!("{root}/project"));
    let folder = std::path::Path::new(&project);
    for own in ["own", "src/nested", "left-out"] {
        std::fs::create_dir_all(folder.join(own).join(".git")).unwrap();
    }
    std::fs::write(
        folder.join("x.code-workspace"),
        r#"{ "folders": [{ "path": "src/nested", "name": " Named " }], } // lenient"#,
    )
    .unwrap();
    std::fs::write(
        folder.join("t3.json"),
        r#"{ "ignoreRepositories": ["left-out"], // lenient
             "scripts": [{ "name": "Dev", "command": "vp dev" }],
             "worktreeLayout": { "create": "make layout", "remove": "make clean" }, }"#,
    )
    .unwrap();
    std::fs::write(std::path::Path::new(root).join("file"), "x").unwrap();
    let connection = database();
    let event = json!({
        "type": "project.created",
        "payload": {
            "projectId": "project",
            "title": "Folders",
            "workspaceRoot": project,
            "trackedFolders": [],
            "defaultModelSelection": null,
            "scripts": [{
                "id": "dev",
                "name": "Dev",
                "command": "vp dev",
                "icon": "play",
                "runOnWorktreeCreate": false,
            }],
            "createdAt": "2026-01-01T00:00:00.000Z",
            "updatedAt": "2026-01-01T00:00:00.000Z",
        },
    });
    apply_project_event(&connection, &event).unwrap();
    connection
}

#[test]
fn answers_for_a_project_with_scripts_as_node_does() {
    let (_folder, root) = temp_directory("folder-answers-");
    let connection = project(&root);
    let id = |case: &Value| case["payload"]["projectId"].as_str().unwrap().to_owned();

    let cases = recorded("workspace.listFolders", &root);
    assert_eq!(cases.len(), 2);
    for case in cases {
        let project = project_of(&connection, &id(&case));
        assert_answer(&case, project.and_then(|project| folders_in(&project, "")));
    }
    let cases = recorded("workspace.layoutCommands", &root);
    assert_eq!(cases.len(), 2);
    for case in cases {
        assert_answer(&case, commands_of(&connection, &id(&case)));
    }
}

#[test]
fn scans_and_refuses_folders_as_node_does() {
    let (_folder, root) = temp_directory("folder-answers-");
    let _connection = project(&root);
    let cases = recorded("workspace.scanFolders", &root);
    assert_eq!(cases.len(), 4);
    for mut case in cases {
        let asked = case["payload"]["workspaceRoot"]
            .as_str()
            .unwrap()
            .to_owned();
        if asked == "relative" {
            let resolved = path_resolve(&["relative"]);
            let detail = format!("Could not read {resolved}.");
            case["exit"]["cause"][0]["error"]["detail"] = json!(detail);
        }
        assert_answer(&case, scan(&asked, ""));
    }
}
