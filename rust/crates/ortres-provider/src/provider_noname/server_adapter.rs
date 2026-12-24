#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/provider-noname/src/server/adapter.ts`: NoName's flavor of the ACP adapter.

use std::collections::HashMap;
use std::sync::Arc;

use ortres_shared::node_runtime::{SelfInvocation, self_invocation_args};
use serde_json::{Value, json};

use super::bridge::NONAME_URL_ENV;
use super::server_status::NONAME_DRIVER_KIND;
use super::settings::{NoNameSettings, no_name_server_url};
use crate::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use crate::provider_acp::server_adapter::acp_negotiated_flag::acp_provider_capabilities_v2;
use crate::provider_acp::server_adapter::acp_runtime::AcpSharedProcessPoolRef;
use crate::provider_acp::server_adapter::acp_session::{AcpSessionFlavor, AcpSessionOptions};
use crate::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpCancelBehavior, AcpResumeMethod, AcpSessionRuntimeLayer, AcpSessionRuntimeOptions,
};
use crate::provider_acp::server_adapter::make_acp_adapter_v2::{
    AcpAdapterV2, AcpAdapterV2Services, make_acp_adapter_v2,
};
use crate::provider_acp::server_adapter::{AcpAdapterV2NativeLogging, AcpAdapterV2RuntimeInput};
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use crate::provider_core::server_driver::ProviderDriverCreateInput;

/// `NoNameProviderCapabilitiesV2`: NoName keeps its own history, so T3 cannot roll a conversation
/// back inside it.
fn no_name_provider_capabilities_v2() -> Value {
    let mut capabilities = acp_provider_capabilities_v2();
    capabilities["sessions"]["supportsModelSwitchInSession"] = json!(true);
    capabilities["threads"]["canRollbackThread"] = json!(false);
    capabilities
}

/// `NoNameAdapterV2Options`.
pub struct NoNameAdapterV2Options {
    pub instance_id: String,
    pub settings: NoNameSettings,
    pub environment: HashMap<String, String>,
    pub self_invocation: SelfInvocation,
    pub native_logging: Option<Arc<dyn Fn(&str) -> AcpAdapterV2NativeLogging + Send + Sync>>,
}

fn build_no_name_acp_spawn_input(
    self_invocation: &SelfInvocation,
    settings: &NoNameSettings,
    cwd: &str,
    environment: HashMap<String, String>,
) -> AcpSpawnInput {
    let mut env = environment;
    env.insert("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned());
    env.insert(NONAME_URL_ENV.to_owned(), no_name_server_url(settings));
    AcpSpawnInput {
        command: self_invocation.command.clone(),
        args: self_invocation_args(self_invocation, &["noname-acp".to_owned()]),
        cwd: cwd.to_owned(),
        env: Some(env),
        extend_env: None,
        shell: None,
    }
}

fn make_no_name_acp_adapter_flavor(
    options: &NoNameAdapterV2Options,
    session_runtime: AcpSessionRuntimeLayer,
) -> AcpSessionFlavor {
    let self_invocation = options.self_invocation.clone();
    let settings = options.settings.clone();
    let environment = options.environment.clone();
    let make_runtime = Arc::new(
        move |input: AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>| {
            let mut environment = environment.clone();
            environment.extend(input.process_environment.clone().unwrap_or_default());
            let spawn =
                build_no_name_acp_spawn_input(&self_invocation, &settings, &input.cwd, environment);
            session_runtime(AcpSessionRuntimeOptions {
                // T3 has the thread's history; NoName's replay would repeat it.
                resume_method: Some(AcpResumeMethod::Resume),
                // Stop ends only once NoName reports the turn over, so nothing keeps writing after.
                cancel_behavior: Some(AcpCancelBehavior::WaitForPrompt),
                ..AcpSessionRuntimeOptions::from_adapter_input(input, spawn)
            })
        },
    );
    let mut flavor = AcpSessionFlavor::new(
        NONAME_DRIVER_KIND.to_owned(),
        no_name_provider_capabilities_v2(),
        make_runtime,
    );
    flavor.runtime_harness = Some("NoName".to_owned());
    flavor
}

/// `makeNoNameAdapterV2`.
async fn make_no_name_adapter_v2(
    options: NoNameAdapterV2Options,
    services: AcpAdapterV2Services,
    session_runtime: AcpSessionRuntimeLayer,
) -> AcpAdapterV2 {
    let flavor = make_no_name_acp_adapter_flavor(&options, session_runtime);
    make_acp_adapter_v2(
        AcpSessionOptions {
            instance_id: options.instance_id,
            flavor: Arc::new(flavor),
            self_invocation: options.self_invocation,
            client_terminals: None,
            native_logging: options.native_logging,
            continuation_requests: None,
            test_hooks: None,
        },
        services,
    )
    .await
}

/// `NoNameAdapterV2Driver.create`. Nothing in it can fail here, so it has no
/// `ProviderAdapterDriverCreateError`.
pub async fn create_no_name_adapter_v2(
    input: &ProviderDriverCreateInput<NoNameSettings>,
    services: &AcpDriverServices,
) -> AcpAdapterV2 {
    make_no_name_adapter_v2(
        NoNameAdapterV2Options {
            instance_id: input.instance_id.clone(),
            settings: NoNameSettings {
                enabled: input.enabled,
                ..input.config.clone()
            },
            environment: services.merge_environment(&input.environment),
            self_invocation: services.self_invocation.clone(),
            native_logging: Some(services.native_logging(NONAME_DRIVER_KIND)),
        },
        services.adapter.clone(),
        Arc::clone(&services.session_runtime),
    )
    .await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use futures::FutureExt;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_acp::server_adapter::acp_runtime::AcpRuntimeRef;
    use crate::provider_acp::server_adapter::acp_wire_test_support::{
        WireScript, WireSession, answer, outbound, selection, wire_input,
    };
    use crate::provider_core::server_driver_snapshot_test_support::{acp_services, create_input};

    #[test]
    fn switches_models_in_a_session_but_never_rolls_back() {
        let capabilities = no_name_provider_capabilities_v2();
        assert_eq!(
            capabilities["sessions"]["supportsModelSwitchInSession"],
            true
        );
        assert_eq!(capabilities["threads"]["canRollbackThread"], false);
    }

    #[test]
    fn launches_the_bridge_through_the_running_cli() {
        let settings = NoNameSettings {
            server_url: "http://10.0.0.5:9000/".to_owned(),
            ..NoNameSettings::default()
        };
        let invocation = SelfInvocation {
            command: "/usr/bin/node".to_owned(),
            entrypoint: Some("/opt/t3/bin.js".to_owned()),
        };
        let environment = HashMap::from([
            ("A".to_owned(), "b".to_owned()),
            (NONAME_URL_ENV.to_owned(), "http://elsewhere".to_owned()),
        ]);
        assert_eq!(
            build_no_name_acp_spawn_input(&invocation, &settings, "/work", environment),
            AcpSpawnInput {
                command: "/usr/bin/node".to_owned(),
                args: vec!["/opt/t3/bin.js".to_owned(), "noname-acp".to_owned()],
                cwd: "/work".to_owned(),
                env: Some(HashMap::from([
                    ("A".to_owned(), "b".to_owned()),
                    ("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned()),
                    (
                        "T3_NONAME_URL".to_owned(),
                        "http://10.0.0.5:9000".to_owned()
                    ),
                ])),
                extend_env: None,
                shell: None,
            }
        );
    }

    #[tokio::test]
    async fn resumes_without_a_replay_and_waits_for_a_stopped_prompt() {
        let started: Arc<Mutex<Option<AcpSessionRuntimeOptions>>> = Arc::default();
        let recorded = Arc::clone(&started);
        let session_runtime: AcpSessionRuntimeLayer = Arc::new(move |options| {
            *recorded.lock().unwrap() = Some(options);
            std::future::ready(Ok(
                WireScript::new(Vec::new()).runtime(wire_input()) as AcpRuntimeRef
            ))
            .boxed()
        });
        let options = NoNameAdapterV2Options {
            instance_id: "instance".to_owned(),
            settings: NoNameSettings::default(),
            environment: HashMap::from([
                ("A".to_owned(), "instance".to_owned()),
                ("B".to_owned(), "instance".to_owned()),
            ]),
            self_invocation: SelfInvocation {
                command: "t3".to_owned(),
                entrypoint: None,
            },
            native_logging: None,
        };
        let flavor = make_no_name_acp_adapter_flavor(&options, session_runtime);
        assert_eq!(flavor.driver, "noname");
        assert_eq!(flavor.runtime_harness.as_deref(), Some("NoName"));
        let input = AcpAdapterV2RuntimeInput {
            process_environment: Some(HashMap::from([("B".to_owned(), "session".to_owned())])),
            resume_session_id: Some("s".to_owned()),
            ..wire_input()
        };
        assert!((flavor.make_runtime)(input).await.is_ok());
        let started = started.lock().unwrap().take().unwrap();
        assert_eq!(started.resume_session_id.as_deref(), Some("s"));
        assert_eq!(started.resume_method, Some(AcpResumeMethod::Resume));
        assert_eq!(
            started.cancel_behavior,
            Some(AcpCancelBehavior::WaitForPrompt)
        );
        assert_eq!(started.spawn.args, ["noname-acp"]);
        let env = started.spawn.env.as_ref().unwrap();
        assert_eq!(env["A"], "instance");
        assert_eq!(env["B"], "session");
    }

    #[tokio::test]
    async fn runs_a_turn_on_the_model_of_the_thread() {
        let model_option = |current: &str| {
            json!({ "configOptions": [{
                "id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": current,
                "options": [
                    { "value": "default", "name": "NoName default" },
                    { "value": "local/a", "name": "a" },
                ],
            }] })
        };
        let mut session = model_option("default");
        session["sessionId"] = json!("s");
        let script = WireScript::new(vec![
            outbound("initialize", json!("<any>")),
            answer(
                "initialize",
                json!({
                    "protocolVersion": 2,
                    "info": { "name": "noname-acp", "version": "1" },
                    "capabilities": { "session": { "prompt": { "image": {} } } },
                }),
            ),
            outbound(
                "session/new",
                json!({ "cwd": "<workspace>", "mcpServers": "<any>" }),
            ),
            answer("session/new", session),
            outbound(
                "session/set_config_option",
                json!({ "sessionId": "s", "configId": "model", "value": "local/a" }),
            ),
            answer("session/set_config_option", model_option("local/a")),
            outbound("session/prompt", json!("<any>")),
            answer("session/prompt", json!({ "stopReason": "end_turn" })),
        ]);
        let agent = script.clone();
        let services = AcpDriverServices {
            session_runtime: Arc::new(move |_| {
                std::future::ready(Ok(agent.runtime(wire_input()) as AcpRuntimeRef)).boxed()
            }),
            ..acp_services("/home")
        };
        let input = create_input("instance", NoNameSettings::default());
        let adapter = create_no_name_adapter_v2(&input, &services).await;
        let chosen = selection("local/a", &[]);
        let mut session = WireSession::open(&adapter, "approval-required", chosen.clone(), None)
            .await
            .unwrap();
        session.start(1, chosen).await;
        let turn = session.collect_turn().await;
        assert_eq!(turn.last().unwrap()["status"], "completed");
        session.close(&script).await;
    }
}
