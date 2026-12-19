#![allow(dead_code)]
//! Ported from `packages/provider-core/src/server/inferenceGateway.ts`.
//!
//! `InferenceApiProtocol` is defined here from `packages/contracts/src/inference.ts`: the
//! generated `ortres-types` has no shared protocol enum yet. `InferenceGatewayCredential`
//! is the type already ported in `server_mcp_session.rs`.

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

/// `threadOf` callback passed to `attributeSessions`.
pub type ThreadOf = dyn Fn(&str) -> Option<String> + Sync;

/// `InferenceGatewayAccess`: how harnesses reach a linked inference server through T3's
/// gateway. Each method asks for the protocol it speaks. The Effect `Scope` requirement of
/// the credential and attribution methods is the caller's to discharge when wiring this in.
#[derive(Clone)]
pub struct InferenceGatewayAccess {
    /// Undefined when the instance is not linked to a server.
    pub resolve: fn(&str, InferenceApiProtocol) -> Option<ManagedServerResolution>,
    /// Undefined unless the linked server is enabled, ready, and serves the protocol.
    pub managed_server: fn(&str, InferenceApiProtocol) -> Option<ManagedInferenceServer>,
    /// A short-lived credential for the instance's managed server, revoked with the scope.
    pub background_credential: fn(&str, InferenceApiProtocol) -> Option<ManagedServerCredential>,
    /// For a harness process that serves many threads: attributed to the instance, counted
    /// as chat, and valid until the scope (the process) closes.
    pub instance_credential: fn(&str, InferenceApiProtocol) -> Option<ManagedServerCredential>,
    /// Lets the instance's shared harness name the thread behind a request: the gateway asks
    /// `thread_of` with the harness session id the request carries, until the scope closes.
    pub attribute_sessions: fn(&str, &ThreadOf),
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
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

    fn attribute(instance_id: &str, thread_of: &ThreadOf) {
        assert_eq!(instance_id, "shared");
        assert_eq!(thread_of("session-9"), Some("thread-9".to_string()));
        assert_eq!(thread_of("unknown"), None);
    }

    fn access() -> InferenceGatewayAccess {
        InferenceGatewayAccess {
            resolve,
            managed_server,
            background_credential: credential,
            instance_credential: credential,
            attribute_sessions: attribute,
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

    #[test]
    fn resolve_reports_managed_unmanaged_and_missing() {
        let access = access();
        assert_eq!(
            (access.resolve)("linked", InferenceApiProtocol::ChatCompletions),
            Some(ManagedServerResolution::Managed { server: server() })
        );
        assert_eq!(
            (access.resolve)("local", InferenceApiProtocol::Responses),
            Some(ManagedServerResolution::Unmanaged {
                reason: "Not linked to a server.".to_string(),
                local: Some(true),
            })
        );
        assert_eq!(
            (access.resolve)("linked", InferenceApiProtocol::Messages),
            None
        );
        assert_eq!(
            (access.managed_server)("linked", InferenceApiProtocol::ChatCompletions),
            Some(server())
        );
        assert_eq!(
            (access.managed_server)("local", InferenceApiProtocol::ChatCompletions),
            None
        );
    }

    #[test]
    fn credentials_carry_the_server_and_token() {
        let access = access();
        let managed =
            (access.background_credential)("linked", InferenceApiProtocol::ChatCompletions)
                .expect("background credential");
        assert_eq!(managed.server.server_id, "srv-1");
        assert_eq!(managed.credential.token, "token-1");
        assert_eq!(
            managed.credential.base_url,
            "https://gateway.example.com/inference/srv-1/v1"
        );
        let instance =
            (access.instance_credential)("linked", InferenceApiProtocol::ChatCompletions)
                .expect("instance credential");
        assert_eq!(instance, managed);
        assert_eq!(
            (access.background_credential)("local", InferenceApiProtocol::ChatCompletions),
            None
        );
    }

    #[test]
    fn attribute_sessions_asks_thread_of_with_the_harness_session_id() {
        let access = access();
        let thread_of = |harness_session_id: &str| match harness_session_id {
            "session-9" => Some("thread-9".to_string()),
            _ => None,
        };
        (access.attribute_sessions)("shared", &thread_of);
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
