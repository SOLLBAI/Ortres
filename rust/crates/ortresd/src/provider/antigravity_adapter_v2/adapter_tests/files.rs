//! `AntigravityAdapterV2.test.ts`: the client file system, workspace changes and subagent reads.

use futures::FutureExt;
use ortres_provider::provider_acp::server_adapter::node_status::AcpDeferred;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use pretty_assertions::assert_eq;

use super::super::*;
use super::harness::*;
use super::mock_agent::{Agent, PromptFn, SESSION_ID, Script, end_turn};

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn write(path: &Path, contents: impl AsRef<[u8]>) {
    std::fs::write(path, contents).expect("a file in a temp folder");
}

async fn read(agent: &Agent, path: &Path) -> Result<Value, AcpError> {
    agent
        .read_text_file(json!({ "sessionId": SESSION_ID, "path": text(path) }))
        .await
}

// AntigravityAdapterV2.test.ts:374
#[tokio::test]
async fn serves_confined_reads_and_leaves_edits_to_the_agents_diff_tools() {
    let env = Env::new();
    let agent = Agent::new(Script::default());
    let adapter = env.adapter(&agent).await;
    let workspace = tempfile::tempdir().expect("a workspace");
    let outside = tempfile::tempdir().expect("another folder");
    let outside_file = outside.path().join("secret.txt");
    write(&outside_file, "secret");
    let attachment = Path::new(&env.host.attachments_dir).join("pasted.txt");
    write(&attachment, "pasted");

    let _session = Session::open(&adapter, "thread-containment", &text(workspace.path())).await;
    // agy runs shell commands from its lexicographically first root, so attachments
    // must reach it through client reads, never as an extra workspace root.
    agent.started(|started| {
        assert!(started.extra_roots.as_ref().is_none_or(Vec::is_empty));
        assert_eq!(
            started.client_capabilities["fs"],
            json!({ "readTextFile": true, "writeTextFile": false })
        );
        assert_eq!(started.client_info_name, "zed");
    });
    assert!(!agent.has_request_handler("write_text_file"));
    assert!(agent.has_request_handler("read_text_file"));

    let inside = workspace.path().join("src").join("inside.ts");
    std::fs::create_dir_all(workspace.path().join("src")).expect("a folder");
    write(&inside, "inside");
    let pasted = read(&agent, &attachment).await.expect("an attachment read");
    assert_eq!(pasted["content"], "pasted");
    write(&inside, "\u{feff}first\né中🙂\nlast");
    let sliced = agent
        .read_text_file(json!({
            "sessionId": SESSION_ID, "path": text(&inside), "line": 2, "limit": 1,
        }))
        .await
        .expect("a sliced read");
    assert_eq!(sliced["content"], "é中🙂");
    write(&inside, "inside");
    let binaries: [(&str, &[u8]); 2] = [
        (
            "image.png",
            &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a],
        ),
        ("data.bin", &[0x61, 0, 0x62]),
    ];
    for (name, bytes) in binaries {
        let binary = workspace.path().join(name);
        write(&binary, bytes);
        let error = read(&agent, &binary).await.expect_err("binary is refused");
        assert_eq!(error.code, -32602, "{name} is refused as binary");
    }
    assert!(read(&agent, &outside_file).await.is_err());
    // Creating a symlink needs a privilege on Windows.
    #[cfg(unix)]
    {
        let link = workspace.path().join("linked-secret.txt");
        std::os::unix::fs::symlink(&outside_file, &link).expect("a symlink");
        assert!(
            read(&agent, &link).await.is_err(),
            "a read through an escaping symlink is denied"
        );
        let inside_link = workspace.path().join("inside-link.ts");
        std::os::unix::fs::symlink(&inside, &inside_link).expect("a symlink");
        let via = read(&agent, &inside_link).await.expect("an inside link");
        assert_eq!(via["content"], "inside");
    }
}

// AntigravityAdapterV2.test.ts:529
#[tokio::test]
async fn confines_file_requests_to_the_workspace_of_the_turn_in_progress() {
    let env = Env::new();
    let document = Path::new(&env.host.attachments_dir).join("native-pdf.pdf");
    write(&document, "%PDF-1.7");
    let received = AcpDeferred::<Value>::new();
    let prompt: PromptFn = Arc::new({
        let received = received.clone();
        move |_, payload, _| {
            received.succeed(payload);
            std::future::pending().boxed()
        }
    });
    let agent = Agent::new(Script {
        prompt: Some(prompt),
        prompt_capabilities: Some(json!({ "image": true, "audio": true, "embeddedContext": true })),
        ..Script::default()
    });
    let adapter = env.adapter(&agent).await;
    let workspace_a = tempfile::tempdir().expect("a workspace");
    let workspace_b = tempfile::tempdir().expect("a workspace");
    write(&workspace_a.path().join("a.txt"), "from a");
    write(&workspace_b.path().join("b.txt"), "from b");
    let thread = "thread-workspace-change";
    let mut session = Session::open(&adapter, thread, &text(workspace_a.path())).await;
    let mut turn = session.turn(1, "read b.txt", false);
    turn["runtimePolicy"] = policy(&text(workspace_b.path()));
    turn["message"]["attachments"] = json!([{
        "type": "file",
        "id": "native-pdf",
        "name": "diagram.pdf",
        "mimeType": "application/pdf",
        "sizeBytes": 9,
    }]);
    turn["appContext"] = json!([
        { "key": "agent_profile", "text": "Only flag real bugs.", "trusted": true },
        { "key": "mcp_app_item-1", "text": "Pressed: blue" },
    ]);
    tokio::spawn(session.runtime.start_turn(Session::input(turn)));
    session
        .until(|event| event["type"] == "provider_turn.updated")
        .await;
    let sent = soon(received.wait()).await;
    let blocks = sent["prompt"].as_array().expect("content blocks");
    let links: Vec<&Value> = blocks
        .iter()
        .filter(|block| block["type"] == "resource_link")
        .collect();
    let url = reqwest::Url::from_file_path(&document).expect("a file URL");
    assert_eq!(
        links,
        vec![&json!({
            "type": "resource_link",
            "uri": url.as_str(),
            "name": "diagram.pdf",
            "mimeType": "application/pdf",
            "size": 8,
        })]
    );
    let escaped = Value::String(text(&document)).to_string();
    assert!(
        sent["prompt"]
            .to_string()
            .contains(escaped.trim_matches('"'))
    );
    let prompt_text: Vec<&str> = blocks
        .iter()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect();
    let prompt_text = prompt_text.join("\n");
    assert!(prompt_text.contains("<agent_profile>Only flag real bugs.</agent_profile>"));
    assert!(
        prompt_text.contains("<external_mcp_app_item-1>Pressed: blue</external_mcp_app_item-1>")
    );
    let from_b = read(&agent, &workspace_b.path().join("b.txt"))
        .await
        .expect("the turn's workspace");
    assert_eq!(from_b["content"], "from b");
    assert!(
        read(&agent, &workspace_a.path().join("a.txt"))
            .await
            .is_err(),
        "the previous workspace is no longer readable"
    );
}

#[tokio::test]
async fn reads_relative_paths_dotdot_names_and_added_workspace_folders() {
    let env = Env::new();
    let agent = Agent::new(Script::default());
    let adapter = env.adapter(&agent).await;
    let workspace = tempfile::tempdir().expect("a workspace");
    let added = tempfile::tempdir().expect("an added folder");
    std::fs::create_dir_all(workspace.path().join("src")).expect("a folder");
    write(&workspace.path().join("src").join("inside.ts"), "inside");
    write(&workspace.path().join("..notes.txt"), "dotdot");
    let added_file = added.path().join("note.txt");
    write(&added_file, "from added");
    let workspace_policy = json!({
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "cwd": text(workspace.path()),
        "workspace": {
            "folders": [
                { "name": "primary", "path": text(workspace.path()), "isGitRepository": false },
                { "name": "added", "path": text(added.path()), "isGitRepository": false },
            ],
            "extraRoots": [text(added.path())],
        },
    });
    let runtime = soon(adapter.open_session(open_input(
        "thread-added-folders",
        selection(&[]),
        workspace_policy.clone(),
    )))
    .await
    .expect("the session opens");
    let mut session = Session::of(
        runtime,
        "thread-added-folders",
        &text(workspace.path()),
        workspace_policy.clone(),
    )
    .await;
    let mut turn = session.turn(1, "check files", false);
    turn["runtimePolicy"] = workspace_policy;
    session.start_input(turn).await;
    session.through_terminal().await;

    assert_eq!(
        read(&agent, &added_file)
            .await
            .expect("an added folder read")["content"],
        "from added"
    );
    let relative = Path::new("src").join("inside.ts");
    assert_eq!(
        read(&agent, &relative).await.expect("a relative read")["content"],
        "inside"
    );
    assert_eq!(
        read(&agent, &workspace.path().join("..notes.txt"))
            .await
            .expect("a ..notes read")["content"],
        "dotdot"
    );

    let mut turn = session.turn(2, "check files again", true);
    turn["runtimePolicy"] = policy(&text(workspace.path()));
    session.start_input(turn).await;
    session.through_terminal().await;
    assert!(
        read(&agent, &added_file).await.is_err(),
        "a removed folder is no longer readable"
    );
    assert_eq!(
        read(&agent, &workspace.path().join("src").join("inside.ts"))
            .await
            .expect("the workspace stays readable")["content"],
        "inside"
    );
}

const STEP_ERROR: &str = "Model produced invalid output. (\"model output error\")";

// AntigravityAdapterV2.test.ts:2475
#[tokio::test]
async fn completes_a_read_t3_served_when_the_agent_later_fails_it_with_a_step_error() {
    let env = Env::new();
    let workspace = tempfile::tempdir().expect("a workspace");
    let outside = tempfile::tempdir().expect("another folder");
    let served = workspace.path().join("served.ts");
    write(&served, "export {};");
    let denied = outside.path().join("secret.txt");
    write(&denied, "secret");
    let unseen = workspace.path().join("unseen.ts");
    let retried = workspace.path().join("retried.ts");
    // agy_acp_server announces a subagent's client_view_file on the parent session,
    // never completes it, then fails every open call with the next step error.
    let prompt: PromptFn = Arc::new({
        let (served, denied) = (served.clone(), denied.clone());
        let (unseen, retried) = (unseen.clone(), retried.clone());
        move |agent: Agent, _, _| {
            let (served, denied) = (served.clone(), denied.clone());
            let (unseen, retried) = (unseen.clone(), retried.clone());
            async move {
                // The agent's own view_file never reaches T3, so it must not take a served read.
                let reads = [
                    ("call_native", &served, "Running view_file"),
                    ("call_served", &served, "Running client_view_file"),
                    ("call_missing", &retried, "Running client_view_file"),
                    ("call_retried", &retried, "Running client_view_file"),
                    ("call_denied", &denied, "Running client_view_file"),
                    ("call_unseen", &unseen, "Running client_view_file"),
                ];
                for (id, target, title) in reads {
                    agent
                        .send(json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": id,
                            "title": title,
                            "kind": "read",
                            "status": "in_progress",
                            "rawInput": { "absolute_path": text(target) },
                            "locations": [{ "path": text(target) }],
                        }))
                        .await;
                }
                let serve = async |target: &Path| {
                    let _ = agent
                        .read_text_file(json!({
                            "sessionId": "subagent-conversation", "path": text(target),
                        }))
                        .await;
                };
                serve(&served).await;
                serve(&retried).await;
                write(&retried, "export {};");
                serve(&retried).await;
                serve(&denied).await;
                for (id, ..) in reads {
                    agent
                        .send(json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": id,
                            "status": "failed",
                            "rawOutput": STEP_ERROR,
                        }))
                        .await;
                }
                end_turn()
            }
            .boxed()
        }
    });
    let agent = Agent::with_prompt(prompt);
    let adapter = env.adapter(&agent).await;
    let mut session =
        Session::open(&adapter, "thread-subagent-reads", &text(workspace.path())).await;
    session.start(1, false).await;
    let events = session.through_terminal().await;
    let first = |native_id: &str, status: &str| {
        events.iter().position(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["nativeItemRef"]["nativeId"] == native_id
                && event["turnItem"]["status"] == status
        })
    };
    // T3 completes a served read itself instead of leaving it running until the flush.
    let served_at = first("call_served", "completed").expect("the served read completes");
    let native_failed = first("call_native", "failed").expect("the native read fails");
    assert!(served_at < native_failed);
    let read = |native_id: &str| {
        let item = last_item(&events, native_id).expect("a tool item");
        assert_eq!(item["type"], "dynamic_tool");
        (item["status"].clone(), item.get("output").cloned())
    };
    let failed = (json!("failed"), Some(json!(STEP_ERROR)));
    assert_eq!(read("call_served"), (json!("completed"), None));
    assert_eq!(read("call_retried"), (json!("completed"), None));
    assert_eq!(read("call_native"), failed);
    assert_eq!(read("call_missing"), failed);
    assert_eq!(read("call_denied"), failed);
    assert_eq!(read("call_unseen"), failed);
}
