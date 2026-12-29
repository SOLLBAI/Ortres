//! The cases of `apps/server/src/mcp/toolkits/environment/handlers.test.ts` that run here.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use futures::future::BoxFuture;
use ortres_orchestration::thread_command_executor;
use pretty_assertions::assert_eq;

use super::*;
use crate::mcp::thread_access::tests::{Threads, live_thread_shell};
use crate::mcp::toolkits::tasks::handlers::tests::scope;

const THREAD: &str = "thread:tasks";

/// Settings that take a patch by replacing whole fields. `None` when they cannot be used.
struct Settings(Mutex<Option<Value>>);

impl ServerSettingsService for Settings {
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, Value>> {
        let current = self.0.lock().unwrap().clone();
        async move { current.ok_or(Value::Null) }.boxed()
    }

    fn update_settings(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        if let Some(settings) = self.0.lock().unwrap().as_mut() {
            for (key, value) in patch.as_object().unwrap() {
                settings[key] = value.clone();
            }
        }
        self.get_settings()
    }
}

fn settings() -> Settings {
    Settings(Mutex::new(Some(json!({
        "newWorktreesStartFromOrigin": true,
        "enableProviderUpdateChecks": true,
        "backgroundActivity": { "schemaVersion": 1, "profile": "balanced", "overrides": {} },
        "sourceControlWritingStyle": {
            "mode": "custom",
            "customInstructions": "é".repeat(MAX_INSTRUCTIONS + 1),
            "followChangeRequestTemplates": true,
        },
        "addProjectBaseDirectory": "/hidden",
    }))))
}

fn descriptor_of(environment_id: &str) -> Value {
    json!({
        "environmentId": environment_id,
        "label": "Desk",
        "platform": { "os": "linux", "arch": "x64" },
        "serverVersion": "1.2.3",
        "capabilities": {},
    })
}

fn own_descriptor() -> Value {
    descriptor_of(&scope().environment_id)
}

#[tokio::test]
async fn reads_the_identity_and_only_the_preferences() {
    let threads = Threads::of([live_thread_shell(THREAD)]);
    let read = read_environment(&scope(), &threads, &own_descriptor(), &settings()).await;
    let expected = json!({
        "environmentId": scope().environment_id,
        "label": "Desk",
        "serverVersion": "1.2.3",
        "platform": { "os": "linux", "arch": "x64" },
        "preferences": {
            "newWorktreesStartFromOrigin": true,
            "enableProviderUpdateChecks": true,
            "backgroundActivity": { "profile": "balanced" },
            "sourceControlWritingStyle": {
                "mode": "custom",
                "followChangeRequestTemplates": true,
                "customInstructions": "é".repeat(MAX_INSTRUCTIONS),
                "truncated": true,
            },
        },
    });
    assert_eq!(read, Ok(expected));
}

#[tokio::test]
async fn refuses_a_foreign_credential_and_hides_why_settings_fail() {
    let threads = Threads::of([live_thread_shell(THREAD)]);
    let elsewhere = descriptor_of("environment:other");
    let read = read_environment(&scope(), &threads, &elsewhere, &settings()).await;
    assert_eq!(
        read.unwrap_err().message,
        "This credential belongs to another environment."
    );
    let broken = Settings(Mutex::new(None));
    let read = read_environment(&scope(), &threads, &own_descriptor(), &broken).await;
    assert_eq!(read, Err(unavailable()));
}

async fn update_as(
    shell: Value,
    settings: &Settings,
    patch: Value,
) -> Result<Value, OrchestratorMcpFailure> {
    let (scope, descriptor) = (scope(), own_descriptor());
    let write = update_preferences(&scope, &descriptor, settings, patch);
    let executor = thread_command_executor::layer();
    write_environment(&scope, &Threads::of([shell]), &executor, write).await
}

#[tokio::test]
async fn updates_what_the_patch_names() {
    let settings = settings();
    let arguments = json!({
        "environmentId": scope().environment_id,
        "defaultThreadEnvMode": "worktree",
        "enableProviderUpdateChecks": false,
    });
    let patch = patch(arguments.as_object().unwrap()).unwrap();
    assert_eq!(
        patch,
        json!({ "defaultThreadEnvMode": "worktree", "enableProviderUpdateChecks": false })
    );
    let updated = update_as(live_thread_shell(THREAD), &settings, patch).await;
    let updated = updated.unwrap();
    assert_eq!(updated["defaultThreadEnvMode"], "worktree");
    assert_eq!(updated["enableProviderUpdateChecks"], false);
    assert_eq!(updated["newWorktreesStartFromOrigin"], true);
}

#[tokio::test]
async fn a_caller_below_full_access_changes_nothing() {
    let settings = settings();
    let mut shell = live_thread_shell(THREAD);
    shell["runtimeMode"] = json!("approval-required");
    let patch = json!({ "enableProviderUpdateChecks": false });
    let refused = update_as(shell, &settings, patch).await.unwrap_err();
    assert_eq!(refused.code, "capability_denied");
    let current = settings.get_settings().await.unwrap();
    assert_eq!(current["enableProviderUpdateChecks"], true);
}

#[test]
fn what_node_must_read_makes_no_patch() {
    for arguments in [
        json!({ "extra": true }),
        json!({ "defaultThreadEnvMode": "cloud" }),
        json!({ "newWorktreesStartFromOrigin": null }),
        json!({ "backgroundActivity": { "profile": "custom" } }),
        json!({ "backgroundActivity": {} }),
        json!({ "sourceControlWritingStyle": { "mode": "own" } }),
        json!({ "sourceControlWritingStyle": { "truncated": true } }),
    ] {
        assert_eq!(patch(arguments.as_object().unwrap()), None, "{arguments}");
    }
    let cleared = json!({
        "defaultThreadEnvMode": null,
        "sourceControlWritingStyle": { "customInstructions": "" },
    });
    assert_eq!(patch(cleared.as_object().unwrap()), Some(cleared));
}
