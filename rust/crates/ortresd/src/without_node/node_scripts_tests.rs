#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;
use std::sync::atomic::Ordering;

use ortres_provider::provider_core::server_text_generation_prompts::prompt_from_message_input::ThreadTitlePromptInput;
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_provider::provider_options::ModelSelection;
use pretty_assertions::assert_eq;

use super::*;
use crate::provider::built_in_drivers::tests::no_name;
use crate::provider::drivers::antigravity_driver::driver_tests::{Fixture, soon};
use crate::test_program::write_program;
use crate::without_node::js_helper;

/// A program as npm installs it, which would need Node.
pub(in crate::without_node) fn install_script(folder: &Path) -> String {
    let (name, content) = if cfg!(windows) {
        let shim = "@ECHO off\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n)\r\n";
        ("codex.cmd", shim)
    } else {
        ("codex", "#!/usr/bin/env node\n")
    };
    install(&folder.join(name), content)
}

fn install(path: &Path, content: &str) -> String {
    write_program(path, content);
    path.to_string_lossy().into_owned()
}

/// An instance of No Name, whose status fails here, with `config` beside its own settings.
async fn instance(path: &Path, config: Value) -> ProviderInstance {
    let fixture = Fixture::new();
    let (driver, is_up) = no_name(&fixture);
    is_up.store(false, Ordering::SeqCst);
    let environment = HashMap::from([("PATH".to_owned(), "/nowhere".to_owned())]);
    let helper = js_helper::tests::without_node();
    let mut drivers = saying_what_needs_node(vec![driver], environment, "/home/someone", &helper);
    let path = json!({ "name": "PATH", "value": path.to_string_lossy(), "sensitive": false });
    let input = ProviderDriverCreateInput {
        instance_id: "lab".to_owned(),
        display_name: None,
        accent_color: None,
        environment: vec![path],
        enabled: true,
        inference_server_id: None,
        config,
    };
    let made = drivers.remove(0).create(input, Scope::default()).await;
    made.map_err(|error| error.detail).unwrap()
}

fn missing_node(instance: &ProviderInstance) -> Option<MissingNode> {
    let members = instance
        .driver_members
        .downcast_ref::<BuiltInDriverMembers>();
    members.unwrap().sessions.missing_node.clone()
}

/// No Name writes no text, so each of them fails.
async fn text_failure(instance: &ProviderInstance) -> TextGenerationError {
    let members = instance
        .driver_members
        .downcast_ref::<BuiltInDriverMembers>();
    let texts = Arc::clone(&members.unwrap().text_generation);
    let selection = ModelSelection {
        instance_id: "lab".to_owned(),
        model: "default".to_owned(),
        options: None,
    };
    let input = ThreadTitlePromptInput {
        linked_context: None,
        message: "Hello".to_owned(),
        project_title: None,
        previous_title: None,
        fork_source: None,
        attachments: None,
        instructions: None,
    };
    soon(texts.generate_thread_title("/work", &selection, input))
        .await
        .map(|_| ())
        .unwrap_err()
}

#[tokio::test]
async fn a_failed_status_a_text_and_a_thread_say_that_node_is_missing() {
    let folder = tempfile::tempdir().unwrap();
    let program = install_script(folder.path());
    let config = json!({ "enabled": true, "binaryPath": program });
    let without = instance(folder.path(), config.clone()).await;
    let missing = missing_node(&without).unwrap();
    assert_eq!(soon(missing()).await, Some(refusal(&program)));
    let status = soon((without.snapshot.refresh)()).await;
    assert_eq!(status["status"], "error");
    assert_eq!(status["installed"], true);
    assert_eq!(status["message"], refusal(&program));
    assert_eq!(soon((without.snapshot.get_snapshot)()).await, status);
    let failure = text_failure(&without).await;
    assert_eq!(failure.operation, "generateThreadTitle");
    assert_eq!(failure.detail, refusal(&program));

    let nodes = tempfile::tempdir().unwrap();
    let node = if cfg!(windows) { "node.exe" } else { "node" };
    write_program(nodes.path().join(node), "");
    let with = instance(nodes.path(), config).await;
    assert_eq!(soon(missing_node(&with).unwrap()()).await, None);
    let status = soon((with.snapshot.refresh)()).await;
    assert_eq!(status["status"], "error");
    assert_ne!(status["message"], refusal(&program));
    assert_ne!(text_failure(&with).await.detail, refusal(&program));
}

#[tokio::test]
async fn only_an_instance_that_starts_a_program_of_the_user_is_asked() {
    let folder = tempfile::tempdir().unwrap();
    let program = install_script(folder.path());
    for config in [
        json!({ "enabled": true }),
        json!({ "enabled": true, "binaryPath": program, "setupMode": "managed" }),
        json!({ "enabled": true, "binaryPath": program, "serverUrl": "http://127.0.0.1:1" }),
    ] {
        let instance = instance(folder.path(), config.clone()).await;
        assert!(missing_node(&instance).is_none(), "{config}");
    }
    let native = install(&folder.path().join("native.exe"), "MZ");
    let config = json!({ "enabled": true, "binaryPath": native });
    let instance = instance(folder.path(), config).await;
    assert_eq!(soon(missing_node(&instance).unwrap()()).await, None);
}
