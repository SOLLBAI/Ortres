#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/gateway.ts` (58 lines).
//! Slice 2 of #1432 (C8). `PiGatewaySource` over the merged
//! `provider_core::server_inference_gateway::InferenceGatewayAccess` slice
//! and this slice's
//! `materialize_pi_t3_gateway_extension`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::provider_core::server_inference_gateway::{
    CredentialLease, InferenceApiProtocol, InferenceGatewayAccess,
};
use crate::server_mcp_injection::{PiGatewayLaunch, materialize_pi_t3_gateway_extension};
use crate::server_mcp_session::McpProviderSessionConfig;

/// `PiBackgroundGateway` (lines 11–13): a launch plus the materialized
/// gateway extension path.
#[derive(Debug, Clone, PartialEq)]
pub struct PiBackgroundGateway {
    pub launch: PiGatewayLaunch,
    pub extension_path: String,
}

pub type BackgroundGatewayFuture<'a> =
    Pin<Box<dyn Future<Output = Option<(PiBackgroundGateway, CredentialLease)>> + Send + 'a>>;

/// `PiGatewaySource` (lines 15–22).
pub trait PiGatewaySourceTrait: Send + Sync {
    /// A thread session's gateway, using the credential minted with its MCP session.
    fn for_session(
        &self,
        mcp_session: Option<&McpProviderSessionConfig>,
    ) -> Pin<Box<dyn Future<Output = Option<PiGatewayLaunch>> + Send + '_>>;
    /// Discovery and text generation borrow a background credential for as long as they
    /// keep the lease.
    fn for_background(&self) -> BackgroundGatewayFuture<'_>;
}

/// `unmanaged` (lines 24–27): without T3's gateway service (tests, other
/// hosts) Pi runs unmanaged, as before.
pub struct UnmanagedPiGatewaySource;

impl PiGatewaySourceTrait for UnmanagedPiGatewaySource {
    fn for_session(
        &self,
        _mcp_session: Option<&McpProviderSessionConfig>,
    ) -> Pin<Box<dyn Future<Output = Option<PiGatewayLaunch>> + Send + '_>> {
        Box::pin(async { None })
    }

    fn for_background(&self) -> BackgroundGatewayFuture<'_> {
        Box::pin(async { None })
    }
}

/// `unmanagedPiGatewaySource` (line 58).
pub fn unmanaged_pi_gateway_source() -> Arc<dyn PiGatewaySourceTrait> {
    Arc::new(UnmanagedPiGatewaySource)
}

struct ManagedPiGatewaySource {
    instance_id: String,
    cache_dir: String,
    access: InferenceGatewayAccess,
}

impl PiGatewaySourceTrait for ManagedPiGatewaySource {
    fn for_session(
        &self,
        mcp_session: Option<&McpProviderSessionConfig>,
    ) -> Pin<Box<dyn Future<Output = Option<PiGatewayLaunch>> + Send + '_>> {
        let credential = mcp_session.and_then(|session| session.inference_gateway.clone());
        let instance_id = self.instance_id.clone();
        let access = self.access.clone();
        Box::pin(async move {
            let credential = credential?;
            let server =
                (access.managed_server)(&instance_id, InferenceApiProtocol::ChatCompletions)
                    .await?;
            if server.server_id == credential.server_id {
                Some(PiGatewayLaunch { server, credential })
            } else {
                None
            }
        })
    }

    fn for_background(&self) -> BackgroundGatewayFuture<'_> {
        let instance_id = self.instance_id.clone();
        let cache_dir = self.cache_dir.clone();
        let access = self.access.clone();
        Box::pin(async move {
            let (background, lease) =
                (access.background_credential)(&instance_id, InferenceApiProtocol::ChatCompletions)
                    .await?;
            let extension_path = tokio::task::spawn_blocking(move || {
                materialize_pi_t3_gateway_extension(&cache_dir)
            })
            .await
            .ok()?
            .ok()?;
            let gateway = PiBackgroundGateway {
                launch: PiGatewayLaunch {
                    server: background.server,
                    credential: background.credential,
                },
                extension_path,
            };
            Some((gateway, lease))
        })
    }
}

/// `makePiGatewaySource` (lines 30–56): `None` access yields the unmanaged
/// source; otherwise session credentials are matched against the managed
/// server id, and background launches materialize the gateway extension.
pub fn make_pi_gateway_source(
    instance_id: &str,
    cache_dir: &str,
    access: Option<InferenceGatewayAccess>,
) -> Arc<dyn PiGatewaySourceTrait> {
    match access {
        None => unmanaged_pi_gateway_source(),
        Some(access) => Arc::new(ManagedPiGatewaySource {
            instance_id: instance_id.to_string(),
            cache_dir: cache_dir.to_string(),
            access,
        }),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_core::server_inference_gateway::{
        InferenceApiProtocol as Protocol, ManagedInferenceModel, ManagedInferenceServer,
        ManagedServerCredential,
    };
    use crate::server_gateway_extension_source::PI_T3_GATEWAY_EXTENSION_SOURCE;
    use crate::server_mcp_session::InferenceGatewayCredential;

    fn server() -> ManagedInferenceServer {
        ManagedInferenceServer {
            server_id: "rtx".to_string(),
            display_name: "rtx".to_string(),
            models: vec![ManagedInferenceModel {
                id: "GLM-5.3-Flash".to_string(),
                context_window: Some(813_056),
                max_output_tokens: None,
                reasoning_efforts: Some(vec!["max".to_string()]),
                images: Some(true),
            }],
        }
    }

    fn credential() -> InferenceGatewayCredential {
        InferenceGatewayCredential {
            server_id: "rtx".to_string(),
            base_url: "http://127.0.0.1:43123/inference/rtx/v1".to_string(),
            token: "gateway-secret".to_string(),
        }
    }

    fn session(with_gateway: bool) -> McpProviderSessionConfig {
        McpProviderSessionConfig {
            environment_id: "env-1".to_string(),
            thread_id: "thread-1".to_string(),
            provider_session_id: "session-pi".to_string(),
            provider_instance_id: "pi".to_string(),
            project_id: None,
            agent_profile_id: None,
            endpoint: "http://127.0.0.1:43123/mcp".to_string(),
            authorization_header: "Bearer secret-pi-token".to_string(),
            browser_tools_available: true,
            capabilities: None,
            agent_device_environment: None,
            inference_gateway: if with_gateway {
                Some(credential())
            } else {
                None
            },
            has_pending_wake: None,
        }
    }

    fn managed(instance_id: &str, protocol: Protocol) -> Option<ManagedInferenceServer> {
        if instance_id == "pi" && protocol == Protocol::ChatCompletions {
            Some(server())
        } else {
            None
        }
    }

    fn background(instance_id: &str, protocol: Protocol) -> Option<ManagedServerCredential> {
        managed(instance_id, protocol).map(|found| ManagedServerCredential {
            server: found,
            credential: credential(),
        })
    }

    fn access() -> InferenceGatewayAccess {
        InferenceGatewayAccess {
            resolve: Arc::new(|_, _| Box::pin(async { None })),
            managed_server: Arc::new(|instance_id, protocol| {
                let server = managed(instance_id, protocol);
                Box::pin(async move { server })
            }),
            background_credential: Arc::new(|instance_id, protocol| {
                let held = background(instance_id, protocol);
                Box::pin(async move {
                    held.map(|held| (held, CredentialLease::new(|| Box::pin(async {}))))
                })
            }),
            instance_credential: Arc::new(|_, _| Box::pin(async { None })),
            attribute_sessions: Arc::new(|_, _| {
                Box::pin(async { CredentialLease::new(|| Box::pin(async {})) })
            }),
        }
    }

    // TS: unmanaged source without the gateway service.
    #[tokio::test]
    async fn unmanaged_without_gateway_service() {
        let source = make_pi_gateway_source("pi", "/tmp/cache", None);
        let session = session(true);
        assert!(source.for_session(Some(&session)).await.is_none());
        assert!(source.for_background().await.is_none());
        let direct = unmanaged_pi_gateway_source();
        assert!(direct.for_session(None).await.is_none());
        assert!(direct.for_background().await.is_none());
    }

    // TS: forSession matches the credential's server id against the managed server.
    #[tokio::test]
    async fn for_session_matches_credential_server() {
        let source = make_pi_gateway_source("pi", "/tmp/cache", Some(access()));
        let with_credential = session(true);
        let launch = source
            .for_session(Some(&with_credential))
            .await
            .expect("launch");
        assert_eq!(launch.server.server_id, "rtx");
        assert_eq!(launch.credential.token, "gateway-secret");

        let without = session(false);
        assert!(source.for_session(Some(&without)).await.is_none());
        assert!(source.for_session(None).await.is_none());

        let mut mismatched = session(true);
        mismatched.inference_gateway = Some(InferenceGatewayCredential {
            server_id: "other".to_string(),
            ..credential()
        });
        assert!(source.for_session(Some(&mismatched)).await.is_none());
    }

    // TS: forBackground materializes the gateway extension and returns it.
    #[tokio::test]
    async fn for_background_materializes_gateway_extension() {
        let directory = tempfile::tempdir().expect("tempdir");
        let cache_dir = directory.path().to_string_lossy().into_owned();
        let source = make_pi_gateway_source("pi", &cache_dir, Some(access()));
        let (background, _lease) = source.for_background().await.expect("background");
        assert_eq!(background.launch.server.server_id, "rtx");
        assert_eq!(background.launch.credential.token, "gateway-secret");
        assert!(
            background
                .extension_path
                .ends_with("pi-t3-gateway-extension.ts")
        );
        let contents = std::fs::read_to_string(&background.extension_path).expect("read");
        assert_eq!(contents, PI_T3_GATEWAY_EXTENSION_SOURCE);
    }

    // TS: forBackground is undefined when the extension cannot be written.
    #[tokio::test]
    async fn for_background_without_an_extension_file_is_unmanaged() {
        let directory = tempfile::tempdir().expect("tempdir");
        let file = directory.path().join("cache");
        std::fs::write(&file, "").expect("write");
        let source = make_pi_gateway_source("pi", &file.to_string_lossy(), Some(access()));
        assert!(source.for_background().await.is_none());
    }
}
