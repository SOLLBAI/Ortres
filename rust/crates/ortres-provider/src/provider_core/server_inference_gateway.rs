#![allow(dead_code)]
//! Ported from `packages/provider-core/src/server/inferenceGateway.ts`.
//!
//! `InferenceApiProtocol` is defined here from `packages/contracts/src/inference.ts`: the
//! generated `ortres-types` has no shared protocol enum yet. `InferenceGatewayCredential`
//! is the type already ported in `server_mcp_session.rs`.

use std::sync::Arc;

use futures::future::BoxFuture;

use crate::server_mcp_session::InferenceGatewayCredential;

/// `InferenceApiProtocol`: request protocols a server serves under its base URL, as T3's
/// gateway forwards them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InferenceApiProtocol {
    ChatCompletions,
    Completions,
    Responses,
    Messages,
}

impl InferenceApiProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            InferenceApiProtocol::ChatCompletions => "chat-completions",
            InferenceApiProtocol::Completions => "completions",
            InferenceApiProtocol::Responses => "responses",
            InferenceApiProtocol::Messages => "messages",
        }
    }
}

/// `ManagedInferenceModel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedInferenceModel {
    pub id: String,
    /// The window the server enforces, when it reports one.
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub reasoning_efforts: Option<Vec<String>>,
    /// Whether the model reads images, as its engine reports or T3 checked; absent when
    /// unknown. Harnesses send images unless it is false, so an unknown model refuses them
    /// visibly instead of the harness dropping them unseen.
    pub images: Option<bool>,
}

/// `ManagedInferenceServer`: a linked server whose route for a harness's protocol T3's
/// gateway can carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedInferenceServer {
    pub server_id: String,
    pub display_name: String,
    pub models: Vec<ManagedInferenceModel>,
}

/// `ManagedServerResolution`: why a linked server is or is not managed for a harness; the
/// reason is user-facing text.
#[derive(Debug, Clone, PartialEq)]
pub enum ManagedServerResolution {
    Managed {
        server: ManagedInferenceServer,
    },
    Unmanaged {
        reason: String,
        /// The instance still counts as local, so it must wait rather than run on its own setup.
        local: Option<bool>,
    },
}

/// `ManagedServerCredential`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedServerCredential {
    pub server: ManagedInferenceServer,
    pub credential: InferenceGatewayCredential,
}

type Revoke = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

/// Stands in for the `Scope` a credential or an attribution lives in: it is revoked when this is
/// released or dropped. A drop outside a tokio runtime cannot revoke it.
pub struct CredentialLease(Option<Revoke>);

impl CredentialLease {
    pub fn new(revoke: impl FnOnce() -> BoxFuture<'static, ()> + Send + 'static) -> Self {
        Self(Some(Box::new(revoke)))
    }

    /// Revokes now and waits. Cancelling the caller does not cancel the revocation.
    pub async fn release(mut self) {
        if let Some(revoke) = self.0.take() {
            let _ = tokio::spawn(revoke()).await;
        }
    }
}

impl Drop for CredentialLease {
    fn drop(&mut self) {
        if let Some(revoke) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(revoke());
        }
    }
}

/// `resolve`.
pub type ResolveFn = Arc<
    dyn Fn(&str, InferenceApiProtocol) -> BoxFuture<'static, Option<ManagedServerResolution>>
        + Send
        + Sync,
>;

/// `managedServer`.
pub type ManagedServerFn = Arc<
    dyn Fn(&str, InferenceApiProtocol) -> BoxFuture<'static, Option<ManagedInferenceServer>>
        + Send
        + Sync,
>;

/// `backgroundCredential` and `instanceCredential`: the credential and the lease that keeps it
/// valid.
pub type CredentialFn = Arc<
    dyn Fn(
            &str,
            InferenceApiProtocol,
        ) -> BoxFuture<'static, Option<(ManagedServerCredential, CredentialLease)>>
        + Send
        + Sync,
>;

/// `threadOf` callback passed to `attributeSessions`.
pub type ThreadOf = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// `attributeSessions`: the attribution lasts as long as the lease.
pub type AttributeSessionsFn =
    Arc<dyn Fn(&str, ThreadOf) -> BoxFuture<'static, CredentialLease> + Send + Sync>;

/// `InferenceGatewayAccess`: how harnesses reach a linked inference server through T3's
/// gateway. Each method asks for the protocol it speaks.
#[derive(Clone)]
pub struct InferenceGatewayAccess {
    /// Undefined when the instance is not linked to a server.
    pub resolve: ResolveFn,
    /// Undefined unless the linked server is enabled, ready, and serves the protocol.
    pub managed_server: ManagedServerFn,
    /// A short-lived credential for the instance's managed server, revoked with its lease.
    pub background_credential: CredentialFn,
    /// For a harness process that serves many threads: attributed to the instance, counted
    /// as chat, and valid until its lease (the process) ends.
    pub instance_credential: CredentialFn,
    /// Lets the instance's shared harness name the thread behind a request: the gateway asks
    /// `thread_of` with the harness session id the request carries, until the lease ends.
    pub attribute_sessions: AttributeSessionsFn,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn server() -> ManagedInferenceServer {
        ManagedInferenceServer {
            server_id: "srv-1".to_string(),
            display_name: "Example".to_string(),
            models: vec![ManagedInferenceModel {
                id: "model-a".to_string(),
                context_window: Some(128_000),
                max_output_tokens: None,
                reasoning_efforts: Some(vec!["low".to_string(), "high".to_string()]),
                images: Some(true),
            }],
        }
    }

    fn resolve(
        instance_id: &str,
        protocol: InferenceApiProtocol,
    ) -> Option<ManagedServerResolution> {
        match (instance_id, protocol) {
            ("linked", InferenceApiProtocol::ChatCompletions) => {
                Some(ManagedServerResolution::Managed { server: server() })
            }
            ("local", _) => Some(ManagedServerResolution::Unmanaged {
                reason: "Not linked to a server.".to_string(),
                local: Some(true),
            }),
            _ => None,
        }
    }

    fn managed_server(
        instance_id: &str,
        protocol: InferenceApiProtocol,
    ) -> Option<ManagedInferenceServer> {
        match resolve(instance_id, protocol) {
            Some(ManagedServerResolution::Managed { server }) => Some(server),
            _ => None,
        }
    }

    fn credential(
        instance_id: &str,
        protocol: InferenceApiProtocol,
    ) -> Option<ManagedServerCredential> {
        managed_server(instance_id, protocol).map(|server| ManagedServerCredential {
            server,
            credential: InferenceGatewayCredential {
                server_id: "srv-1".to_string(),
                base_url: "https://gateway.example.com/inference/srv-1/v1".to_string(),
                token: "token-1".to_string(),
            },
        })
    }

    fn lease() -> CredentialLease {
        CredentialLease::new(|| Box::pin(async {}))
    }

    fn access() -> InferenceGatewayAccess {
        let credential: CredentialFn = Arc::new(|instance_id, protocol| {
            let held = credential(instance_id, protocol);
            Box::pin(async move { held.map(|held| (held, lease())) })
        });
        InferenceGatewayAccess {
            resolve: Arc::new(|instance_id, protocol| {
                let resolution = resolve(instance_id, protocol);
                Box::pin(async move { resolution })
            }),
            managed_server: Arc::new(|instance_id, protocol| {
                let server = managed_server(instance_id, protocol);
                Box::pin(async move { server })
            }),
            background_credential: Arc::clone(&credential),
            instance_credential: credential,
            attribute_sessions: Arc::new(|instance_id, thread_of| {
                assert_eq!(instance_id, "shared");
                assert_eq!(thread_of("session-9"), Some("thread-9".to_string()));
                assert_eq!(thread_of("unknown"), None);
                Box::pin(async { lease() })
            }),
        }
    }

    #[test]
    fn protocol_literals_match_the_contract() {
        assert_eq!(
            InferenceApiProtocol::ChatCompletions.as_str(),
            "chat-completions"
        );
        assert_eq!(InferenceApiProtocol::Completions.as_str(), "completions");
        assert_eq!(InferenceApiProtocol::Responses.as_str(), "responses");
        assert_eq!(InferenceApiProtocol::Messages.as_str(), "messages");
    }

    #[tokio::test]
    async fn resolve_reports_managed_unmanaged_and_missing() {
        let access = access();
        assert_eq!(
            (access.resolve)("linked", InferenceApiProtocol::ChatCompletions).await,
            Some(ManagedServerResolution::Managed { server: server() })
        );
        assert_eq!(
            (access.resolve)("local", InferenceApiProtocol::Responses).await,
            Some(ManagedServerResolution::Unmanaged {
                reason: "Not linked to a server.".to_string(),
                local: Some(true),
            })
        );
        assert_eq!(
            (access.resolve)("linked", InferenceApiProtocol::Messages).await,
            None
        );
        assert_eq!(
            (access.managed_server)("linked", InferenceApiProtocol::ChatCompletions).await,
            Some(server())
        );
        assert_eq!(
            (access.managed_server)("local", InferenceApiProtocol::ChatCompletions).await,
            None
        );
    }

    fn counting_lease(revoked: &Arc<AtomicUsize>) -> CredentialLease {
        let revoked = Arc::clone(revoked);
        CredentialLease::new(move || {
            Box::pin(async move {
                revoked.fetch_add(1, Ordering::SeqCst);
            })
        })
    }

    #[tokio::test]
    async fn releasing_a_lease_revokes_once_and_waits() {
        let revoked = Arc::new(AtomicUsize::new(0));
        counting_lease(&revoked).release().await;
        assert_eq!(revoked.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn dropping_a_lease_revokes() {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        drop(CredentialLease::new(move || {
            Box::pin(async move {
                let _ = sender.send(());
            })
        }));
        receiver.await.expect("revoked");
    }

    #[test]
    fn dropping_a_lease_outside_a_runtime_does_not_panic() {
        let revoked = Arc::new(AtomicUsize::new(0));
        drop(counting_lease(&revoked));
        assert_eq!(revoked.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn credentials_carry_the_server_and_token() {
        let access = access();
        let (managed, _lease) =
            (access.background_credential)("linked", InferenceApiProtocol::ChatCompletions)
                .await
                .expect("background credential");
        assert_eq!(managed.server.server_id, "srv-1");
        assert_eq!(managed.credential.token, "token-1");
        assert_eq!(
            managed.credential.base_url,
            "https://gateway.example.com/inference/srv-1/v1"
        );
        let (instance, _lease) =
            (access.instance_credential)("linked", InferenceApiProtocol::ChatCompletions)
                .await
                .expect("instance credential");
        assert_eq!(instance, managed);
        assert!(
            (access.background_credential)("local", InferenceApiProtocol::ChatCompletions)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn attribute_sessions_asks_thread_of_with_the_harness_session_id() {
        let access = access();
        let thread_of: ThreadOf = Arc::new(|harness_session_id| match harness_session_id {
            "session-9" => Some("thread-9".to_string()),
            _ => None,
        });
        let lease = (access.attribute_sessions)("shared", thread_of).await;
        lease.release().await;
    }

    #[test]
    fn model_optionals_default_to_unknown() {
        let model = ManagedInferenceModel {
            id: "model-b".to_string(),
            context_window: None,
            max_output_tokens: None,
            reasoning_efforts: None,
            images: None,
        };
        assert_eq!(model.images, None);
        assert_eq!(model.context_window, None);
    }
}
