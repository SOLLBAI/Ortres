#![allow(dead_code)]

//! Port of `packages/provider-noname/src/server/driver.ts`.

use std::sync::Arc;

use futures::FutureExt;
use serde_json::json;

use super::server_adapter::create_no_name_adapter_v2;
use super::server_status::{
    MakeNoNameClient, NONAME_DRIVER_KIND, NoNameProbeServices,
    build_initial_no_name_provider_snapshot, check_no_name_provider_status,
};
use super::settings::NoNameSettings;
use crate::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use crate::provider_core::server_driver::{
    ProviderDriver, ProviderDriverCreateInput, ProviderDriverMetadata, ProviderInstance,
};
use crate::provider_core::server_driver_snapshot::{
    DriverIdentity, DriverSnapshot, DriverSnapshotInput, DriverSnapshotServices,
    make_driver_snapshot, manual_only_maintenance, snapshot_json, unsupported_text_generation,
};
use crate::provider_core::server_errors::ProviderDriverError;

/// `NoNameDriverEnv`.
#[derive(Clone)]
pub struct NoNameDriverEnv {
    pub adapter: AcpDriverServices,
    pub snapshot: DriverSnapshotServices,
    pub make_no_name_client: MakeNoNameClient,
}

/// `NoNameDriver.create`, with the live snapshot that `ProviderInstance.snapshot` cannot hold.
pub async fn create_no_name_provider_instance(
    input: ProviderDriverCreateInput<NoNameSettings>,
    env: NoNameDriverEnv,
) -> Result<(ProviderInstance, DriverSnapshot<NoNameSettings>), ProviderDriverError> {
    let identity = DriverIdentity::new(NONAME_DRIVER_KIND, &input);
    let effective_config = NoNameSettings {
        enabled: input.enabled,
        ..input.config.clone()
    };
    let snapshot = make_driver_snapshot(
        DriverSnapshotInput {
            settings: effective_config.clone(),
            identity: identity.clone(),
            // NoName is the user's own server; T3 neither installs nor updates it.
            resolve_maintenance: manual_only_maintenance(NONAME_DRIVER_KIND),
            initial: build_initial_no_name_provider_snapshot(
                &effective_config,
                &(env.snapshot.now_iso)(),
            ),
            check: {
                let services = NoNameProbeServices {
                    make_no_name_client: Arc::clone(&env.make_no_name_client),
                    sleep: Arc::clone(&env.snapshot.commands.sleep),
                };
                let now_iso = Arc::clone(&env.snapshot.now_iso);
                Arc::new(move || {
                    let (services, settings) = (services.clone(), effective_config.clone());
                    let checked_at = now_iso();
                    async move {
                        check_no_name_provider_status(&services, &settings, &checked_at).await
                    }
                    .boxed()
                })
            },
            enrich_version_advisory: false,
        },
        &env.snapshot,
    )
    .await
    .map_err(|cause| ProviderDriverError {
        driver: NONAME_DRIVER_KIND.to_owned(),
        instance_id: input.instance_id.clone(),
        detail: "Failed to build NoName snapshot.".to_owned(),
        cause: Some(cause),
    })?;

    let orchestration_adapter = create_no_name_adapter_v2(&input, &env.adapter).await;

    let instance = ProviderInstance {
        instance_id: input.instance_id,
        driver_kind: NONAME_DRIVER_KIND.to_owned(),
        continuation_identity: identity.continuation,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: input.enabled,
        snapshot: snapshot_json(&snapshot).await,
        snapshot_for_cwd: None,
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        consume_reset_credit: None,
        orchestration_adapter: Arc::new(orchestration_adapter),
        text_generation: Arc::new(unsupported_text_generation(
            "NoName does not provide application text generation.",
        )),
        auth: None,
        acp_session_management: None,
    };
    Ok((instance, snapshot))
}

/// `NoNameDriver`.
pub fn no_name_driver(env: NoNameDriverEnv) -> ProviderDriver<NoNameSettings> {
    ProviderDriver::new(
        NONAME_DRIVER_KIND.to_owned(),
        ProviderDriverMetadata {
            display_name: "NoName".to_owned(),
            supports_multiple_instances: Some(true),
            has_default_instance: None,
        },
        json!(NoNameSettings::default()),
        Box::new(NoNameSettings::default),
        Box::new(move |input| {
            let env = env.clone();
            async move { Ok(create_no_name_provider_instance(input, env).await?.0) }.boxed()
        }),
        None,
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::status_test_support::{FakeNoName, probe_services};
    use super::*;
    use crate::provider_acp::server_adapter::acp_wire_test_support::{
        WireScript, WireSession, answer, last_item, last_turn, outbound, selection,
    };
    use crate::provider_core::server_driver_snapshot_test_support::{
        acp_services, create_input, recording_spawner, snapshot_services,
    };
    use crate::provider_core::server_snapshot::ManagedServerProvider;

    fn env() -> (NoNameDriverEnv, Arc<std::sync::Mutex<Vec<String>>>) {
        let (spawn, _) = recording_spawner(|launch| panic!("unexpected {}", launch.command));
        let (services, urls) = probe_services(FakeNoName::default());
        let env = NoNameDriverEnv {
            adapter: acp_services("/home"),
            snapshot: snapshot_services(spawn),
            make_no_name_client: services.make_no_name_client,
        };
        (env, urls)
    }

    #[tokio::test]
    async fn probes_the_configured_server_for_the_instance() {
        let (env, urls) = env();
        let config: NoNameSettings =
            serde_json::from_value(json!({ "serverUrl": "http://10.0.0.5:9000" })).unwrap();
        let (instance, snapshot) =
            create_no_name_provider_instance(create_input("noname-lan", config), env)
                .await
                .unwrap();
        let refreshed = json!(snapshot.refresh().await);
        assert_eq!(refreshed["status"], "ready");
        assert_eq!(refreshed["instanceId"], "noname-lan");
        assert_eq!(
            refreshed["continuation"],
            json!({ "groupKey": "noname:instance:noname-lan" })
        );
        let urls = urls.lock().unwrap().clone();
        assert!(!urls.is_empty() && urls.iter().all(|url| url == "http://10.0.0.5:9000"));
        assert_eq!(instance.orchestration_adapter.driver(), NONAME_DRIVER_KIND);
    }

    #[tokio::test]
    async fn creates_a_disabled_instance_without_a_request() {
        let (env, urls) = env();
        let driver = no_name_driver(env);
        let instance = (driver.create)(ProviderDriverCreateInput {
            enabled: false,
            ..create_input("noname", NoNameSettings::default())
        })
        .await
        .unwrap();
        assert_eq!(instance.snapshot["status"], "disabled");
        assert_eq!(*urls.lock().unwrap(), Vec::<String>::new());
    }

    /// What the bridge sends for a command NoName asks about, then for a turn NoName fails.
    fn bridged_turns() -> Vec<serde_json::Value> {
        let update = |update: serde_json::Value| {
            json!({
                "type": "emit_inbound",
                "label": update["sessionUpdate"],
                "frame": {
                    "kind": "notification",
                    "method": "session/update",
                    "params": { "sessionId": "s", "update": update },
                },
            })
        };
        let arguments = json!({ "command": "echo hello" });
        let mut refused = answer("session/prompt", json!(null));
        refused["frame"] = json!({
            "kind": "response",
            "method": "session/prompt",
            "error": { "code": -32603, "message": "model server is down" },
        });
        vec![
            outbound("session/prompt", json!("<any>")),
            update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "content-1-0",
                "content": { "type": "text", "text": "Running it." },
            })),
            update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "c1",
                "name": "run_command",
                "title": "run_command echo hello",
                "kind": "execute",
                "status": "in_progress",
                "rawInput": arguments,
                "locations": [],
            })),
            json!({
                "type": "emit_inbound",
                "label": "session/request_permission",
                "frame": {
                    "kind": "request",
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": "s",
                        "title": "run_command echo hello",
                        "toolCall": {
                            "toolCallId": "c1",
                            "title": "run_command echo hello",
                            "kind": "execute",
                            "status": "pending",
                            "rawInput": arguments,
                        },
                        "options": [
                            { "optionId": "allow", "name": "Allow once", "kind": "allow_once" },
                            { "optionId": "deny", "name": "Deny", "kind": "reject_once" },
                        ],
                    },
                },
            }),
            json!({
                "type": "expect_outbound",
                "label": "session/request_permission.result",
                "frame": {
                    "kind": "response",
                    "method": "session/request_permission",
                    "result": { "outcome": { "outcome": "selected", "optionId": "allow" } },
                },
            }),
            update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "c1",
                "status": "completed",
                "rawOutput": "hello",
                "content": [{ "type": "content", "content": { "type": "text", "text": "hello" } }],
            })),
            update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "content-1-1",
                "content": { "type": "text", "text": "Done." },
            })),
            update(json!({
                "sessionUpdate": "state_update",
                "state": "idle",
                "stopReason": "end_turn",
            })),
            answer("session/prompt", json!({ "stopReason": "end_turn" })),
            outbound("session/prompt", json!("<any>")),
            refused,
        ]
    }

    #[tokio::test]
    async fn runs_a_whole_turn_through_the_adapter_of_the_instance() {
        let model = json!({
            "id": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": "default",
            "options": [{ "value": "default", "name": "NoName default" }],
        });
        let mut frames = vec![
            outbound("initialize", json!("<any>")),
            answer(
                "initialize",
                json!({
                    "protocolVersion": 2,
                    "info": { "name": "noname-acp", "version": "1" },
                    "capabilities": { "session": { "prompt": { "image": {} } } },
                }),
            ),
            outbound("session/new", json!("<any>")),
            answer(
                "session/new",
                json!({ "sessionId": "s", "configOptions": [model] }),
            ),
        ];
        frames.extend(bridged_turns());
        let script = WireScript::new(frames);
        let launches = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (mut env, _urls) = env();
        env.adapter.session_runtime = {
            let (launches, layer) = (Arc::clone(&launches), script.layer());
            Arc::new(move |options| {
                launches.lock().unwrap().push(options.spawn.clone());
                layer(options)
            })
        };
        let config: NoNameSettings =
            serde_json::from_value(json!({ "serverUrl": "http://10.0.0.5:9000" })).unwrap();
        let input = ProviderDriverCreateInput {
            enabled: false,
            ..create_input("instance", config)
        };
        let (instance, _snapshot) = create_no_name_provider_instance(input, env).await.unwrap();
        let adapter = &*instance.orchestration_adapter;
        let model = || selection("default", &[]);
        let mut session = WireSession::open(adapter, "approval-required", model(), None)
            .await
            .unwrap();

        session.start(1, model()).await;
        let mut events = session.accept_approval().await;
        events.extend(session.collect_turn().await);
        assert_eq!(events.last().unwrap()["status"], "completed");
        let command = last_item(&events, "command_execution");
        assert_eq!(command["status"], "completed");
        assert_eq!(command["input"], "echo hello");
        assert_eq!(command["output"], "hello");
        assert_eq!(
            last_item(&events, "approval_request")["requestKind"],
            "command"
        );
        assert_eq!(last_item(&events, "assistant_message")["text"], "Done.");
        // The bridge passes on no token counts.
        assert_eq!(
            last_turn(&events)["turnTokenUsage"]["usageStatus"],
            "unavailable"
        );

        session.start(2, model()).await;
        let failed = session.collect_turn().await.pop().unwrap();
        assert_eq!(failed["status"], "failed");
        assert_eq!(failed["failure"]["message"], "Provider turn failed.");
        session.close(&script).await;
        let launches = launches.lock().unwrap();
        assert_eq!(launches.len(), 1);
        assert_eq!(launches[0].args, ["noname-acp"]);
        assert_eq!(
            launches[0].env.as_ref().unwrap()["T3_NONAME_URL"],
            "http://10.0.0.5:9000"
        );
    }
}
