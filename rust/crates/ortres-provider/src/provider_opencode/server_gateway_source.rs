#![allow(dead_code)]

//! `makeOpenCodeGatewaySource` of `packages/provider-opencode/src/server/gateway.ts`.

use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::provider_core::server_inference_gateway::{
    InferenceApiProtocol, InferenceGatewayAccess, ManagedInferenceModel, ManagedServerCredential,
    ManagedServerResolution,
};
use crate::provider_opencode::server_gateway::{
    OpenCodeGatewaySource, ProcessGateway, ThreadOfSessionFn, UnmanagedOpenCodeGatewaySource,
    with_open_code_gateway,
};
use crate::provider_opencode::server_open_code_runtime_environment::ProcessEnv;
use crate::server_mcp_session::McpProviderSessionConfig;

const PROTOCOL: InferenceApiProtocol = InferenceApiProtocol::ChatCompletions;

/// `makeOpenCodeGatewaySource`. Without T3's gateway service (tests, other hosts) OpenCode runs
/// unmanaged.
pub fn make_open_code_gateway_source(
    instance_id: &str,
    access: Option<InferenceGatewayAccess>,
) -> Arc<dyn OpenCodeGatewaySource> {
    match access {
        None => Arc::new(UnmanagedOpenCodeGatewaySource),
        Some(gateway) => Arc::new(ManagedOpenCodeGatewaySource {
            instance_id: instance_id.to_owned(),
            gateway,
        }),
    }
}

struct ManagedOpenCodeGatewaySource {
    instance_id: String,
    gateway: InferenceGatewayAccess,
}

fn model_json(model: &ManagedInferenceModel) -> Value {
    let mut entry = json!({ "id": model.id });
    if let Some(context_window) = model.context_window {
        entry["contextWindow"] = json!(context_window);
    }
    if let Some(max_output_tokens) = model.max_output_tokens {
        entry["maxOutputTokens"] = json!(max_output_tokens);
    }
    if let Some(reasoning_efforts) = &model.reasoning_efforts {
        entry["reasoningEfforts"] = json!(reasoning_efforts);
    }
    if let Some(images) = model.images {
        entry["images"] = json!(images);
    }
    entry
}

/// `resolution ?? null`, as `JSON.stringify` writes it.
fn resolution_json(resolution: Option<&ManagedServerResolution>) -> Value {
    match resolution {
        None => Value::Null,
        Some(ManagedServerResolution::Managed { server }) => json!({
            "managed": true,
            "server": {
                "serverId": server.server_id,
                "displayName": server.display_name,
                "models": server.models.iter().map(model_json).collect::<Value>(),
            },
        }),
        Some(ManagedServerResolution::Unmanaged { reason, local }) => {
            let mut value = json!({ "managed": false, "reason": reason });
            if let Some(local) = local {
                value["local"] = json!(local);
            }
            value
        }
    }
}

impl OpenCodeGatewaySource for ManagedOpenCodeGatewaySource {
    fn resolution(&self) -> BoxFuture<'static, Option<ManagedServerResolution>> {
        (self.gateway.resolve)(&self.instance_id, PROTOCOL)
    }

    fn for_process(&self, environment: ProcessEnv) -> BoxFuture<'static, ProcessGateway> {
        let held = (self.gateway.instance_credential)(&self.instance_id, PROTOCOL);
        Box::pin(async move {
            let (credential, lease) = held.await.unzip();
            let lease = Mutex::new(lease);
            // Dropping the lease revokes the credential, also when this is never called.
            let release: Box<dyn Fn() + Send + Sync> = Box::new(move || {
                drop(lease.lock().unwrap_or_else(PoisonError::into_inner).take());
            });
            (
                with_open_code_gateway(environment, credential.as_ref()),
                release,
            )
        })
    }

    fn process_key(&self) -> BoxFuture<'static, String> {
        let resolution = self.resolution();
        Box::pin(async move { resolution_json(resolution.await.as_ref()).to_string() })
    }

    fn for_session(
        &self,
        environment: ProcessEnv,
        mcp_session: Option<McpProviderSessionConfig>,
    ) -> BoxFuture<'static, ProcessEnv> {
        let credential = mcp_session.and_then(|session| session.inference_gateway);
        let gateway = self.gateway.clone();
        let instance_id = self.instance_id.clone();
        Box::pin(async move {
            let Some(credential) = credential else {
                return environment;
            };
            match (gateway.managed_server)(&instance_id, PROTOCOL).await {
                Some(server) if server.server_id == credential.server_id => {
                    let held = ManagedServerCredential { server, credential };
                    with_open_code_gateway(environment, Some(&held))
                }
                _ => environment,
            }
        })
    }

    fn attribute_sessions(
        &self,
        thread_of: ThreadOfSessionFn,
    ) -> BoxFuture<'static, Box<dyn FnOnce() + Send>> {
        let attributed = (self.gateway.attribute_sessions)(&self.instance_id, thread_of);
        Box::pin(async move {
            let lease = attributed.await;
            let release: Box<dyn FnOnce() + Send> = Box::new(move || drop(lease));
            release
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(in crate::provider_opencode) mod tests {
    use pretty_assertions::assert_eq;
    use tokio::sync::mpsc;

    use super::*;
    use crate::provider_core::server_inference_gateway::CredentialLease;
    use crate::provider_opencode::server_gateway::OPENCODE_GATEWAY_TOKEN_ENV;
    use crate::provider_opencode::server_gateway::tests::{credential, server};

    const INSTANCE: &str = "opencode_local";

    /// What a gateway was asked to give back.
    pub type Revoked = mpsc::UnboundedReceiver<&'static str>;

    /// A gateway that answers `resolution` for Chat Completions, as `access` in gateway.test.ts.
    /// `asks` gets the thread lookup of every attribution.
    pub fn access(
        resolution: Option<ManagedServerResolution>,
        asks: mpsc::UnboundedSender<ThreadOfSessionFn>,
    ) -> (InferenceGatewayAccess, Revoked) {
        let (sender, revoked) = mpsc::unbounded_channel();
        let lease = move |what: &'static str| {
            let sender = sender.clone();
            CredentialLease::new(move || {
                Box::pin(async move {
                    let _ = sender.send(what);
                })
            })
        };
        let managed = match &resolution {
            Some(ManagedServerResolution::Managed { server }) => Some(server.clone()),
            _ => None,
        };
        let (linked, attribution) = (managed.clone(), lease.clone());
        let access = InferenceGatewayAccess {
            resolve: Arc::new(move |_, _| {
                let resolution = resolution.clone();
                Box::pin(async move { resolution })
            }),
            managed_server: Arc::new(move |_, _| {
                let server = managed.clone();
                Box::pin(async move { server })
            }),
            background_credential: Arc::new(|_, _| panic!("unused")),
            instance_credential: Arc::new(move |instance_id, protocol| {
                assert_eq!(protocol, InferenceApiProtocol::ChatCompletions);
                let held = linked.clone().map(|server| ManagedServerCredential {
                    server,
                    credential: credential(&format!("held:{instance_id}")),
                });
                let held = held.map(|held| (held, lease("credential")));
                Box::pin(async move { held })
            }),
            attribute_sessions: Arc::new(move |_, thread_of| {
                let _ = asks.send(thread_of);
                let lease = attribution("attribution");
                Box::pin(async move { lease })
            }),
        };
        (access, revoked)
    }

    fn source(
        resolution: Option<ManagedServerResolution>,
    ) -> (Arc<dyn OpenCodeGatewaySource>, Revoked) {
        let (access, revoked) = access(resolution, mpsc::unbounded_channel().0);
        (
            make_open_code_gateway_source(INSTANCE, Some(access)),
            revoked,
        )
    }

    fn managed() -> Option<ManagedServerResolution> {
        Some(ManagedServerResolution::Managed { server: server() })
    }

    fn mcp_session(server_id: &str) -> Option<McpProviderSessionConfig> {
        let mut gateway = credential("secret");
        gateway.server_id = server_id.to_owned();
        Some(McpProviderSessionConfig {
            environment_id: "environment".to_owned(),
            thread_id: "thread".to_owned(),
            provider_session_id: "session".to_owned(),
            provider_instance_id: INSTANCE.to_owned(),
            project_id: None,
            agent_profile_id: None,
            endpoint: "http://127.0.0.1:43123/mcp".to_owned(),
            authorization_header: "Bearer synthetic".to_owned(),
            browser_tools_available: true,
            capabilities: None,
            agent_device_environment: None,
            inference_gateway: Some(gateway),
            has_pending_wake: None,
        })
    }

    // gateway.test.ts:98
    #[tokio::test]
    async fn an_open_code_process_holds_an_instance_credential_and_a_thread_process_uses_its_own() {
        let token = |environment: &ProcessEnv| environment[OPENCODE_GATEWAY_TOKEN_ENV].clone();
        let (linked, mut revoked) = source(managed());
        let (shared, release) = linked.for_process(ProcessEnv::new()).await;
        assert_eq!(token(&shared).as_deref(), Some("held:opencode_local"));
        assert!(revoked.try_recv().is_err(), "the process still runs");
        release();
        release();
        assert_eq!(revoked.recv().await, Some("credential"));
        assert!(revoked.try_recv().is_err(), "revoked once");

        let own = linked
            .for_session(ProcessEnv::new(), mcp_session("rtx"))
            .await;
        assert_eq!(token(&own).as_deref(), Some("secret"));
        let other = linked
            .for_session(ProcessEnv::new(), mcp_session("spark1"))
            .await;
        assert_eq!(other, ProcessEnv::new());
        assert_eq!(
            linked.for_session(ProcessEnv::new(), None).await,
            ProcessEnv::new()
        );

        let (missing, _) = source(Some(ManagedServerResolution::Unmanaged {
            reason: "Inference server rtx does not serve it.".to_owned(),
            local: None,
        }));
        let environment = ProcessEnv::from([("A".to_owned(), Some("1".to_owned()))]);
        assert_eq!(
            missing.for_process(environment.clone()).await.0,
            environment
        );
        let session = missing
            .for_session(ProcessEnv::new(), mcp_session("rtx"))
            .await;
        assert_eq!(session, ProcessEnv::new());
    }

    #[tokio::test]
    async fn the_process_key_is_the_resolution() {
        assert_eq!(source(None).0.process_key().await, "null");
        assert_eq!(
            source(managed()).0.process_key().await,
            r#"{"managed":true,"server":{"serverId":"rtx","displayName":"rtx","models":[{"id":"GLM-5.3-Flash","contextWindow":813056,"maxOutputTokens":32768,"reasoningEfforts":["high"],"images":true},{"id":"tiny","images":false}]}}"#
        );
        let waiting = ManagedServerResolution::Unmanaged {
            reason: "Not ready.".to_owned(),
            local: Some(true),
        };
        assert_eq!(
            source(Some(waiting)).0.process_key().await,
            r#"{"managed":false,"reason":"Not ready.","local":true}"#
        );
        let unmanaged = make_open_code_gateway_source(INSTANCE, None);
        assert_eq!(unmanaged.process_key().await, "");
        assert_eq!(unmanaged.resolution().await, None);
    }
}
