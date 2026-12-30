#![allow(dead_code)]
//! Port of `apps/server/src/provider/ProviderHostLive.ts`.
//!
//! The configured paths, the settings service and local server discovery are inputs.

use std::sync::Arc;

use futures::future::FutureExt;
use ortres_provider::provider_core::server_compatibility::CompatibilityAdvisory;
use ortres_provider::provider_core::server_errors::ProviderCredentialError;
use ortres_provider::provider_core::server_provider_host::{
    ProviderCredentials, ProviderCredentialsBinding, ProviderHost, ProviderHostPaths,
    ProviderHostSettings,
};
use serde_json::Value;

use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::background::background_policy::{BackgroundPolicy, BackgroundScope};
use crate::provider::model_manifest::{
    BUNDLED_MODEL_MANIFEST, ModelManifestData, provider_compatibility,
};
use crate::provider::user_input_attachments::{ChatAttachment, resolve_attachment_path};
use crate::provider::{document_text, provider_credential_store};
use crate::server_lifecycle_events::ServerLifecycleEvents;

/// `discovery.trackAgent`: the returned function stops counting the agent.
pub type TrackAgent = Box<dyn Fn() -> Box<dyn Fn() + Send + Sync> + Send + Sync>;

/// The services `layer` reads.
pub struct ProviderHostServices {
    pub paths: ProviderHostPaths,
    pub settings: ProviderHostSettings,
    pub background_policy: Arc<BackgroundPolicy>,
    pub secrets: Arc<ServerSecretStore>,
    /// Without it provider layers probe at once.
    pub lifecycle_events: Option<ServerLifecycleEvents>,
    pub track_agent: Option<TrackAgent>,
    /// The current manifest; without it the bundled policy still applies.
    pub manifest: Option<Arc<ModelManifestData>>,
}

fn credential_error(operation: &str, cause: SecretStoreError) -> ProviderCredentialError {
    ProviderCredentialError {
        operation: operation.to_owned(),
        cause: Some(cause.to_string()),
    }
}

/// `ProviderCredentialStore.make` with the store's errors as `ProviderCredentialError`.
pub(crate) fn credentials(
    secrets: &Arc<ServerSecretStore>,
    namespace: &str,
    binding_id: &str,
) -> ProviderCredentials {
    let store = provider_credential_store::make(secrets, namespace, binding_id);
    let binding = ProviderCredentialsBinding {
        owner: store.owner.to_owned(),
        key: store.key,
    };
    let bound = || {
        (
            Arc::clone(secrets),
            namespace.to_owned(),
            binding_id.to_owned(),
        )
    };
    let (get_secrets, get_namespace, get_binding) = bound();
    let (set_secrets, set_namespace, set_binding) = bound();
    let (remove_secrets, remove_namespace, remove_binding) = bound();
    ProviderCredentials {
        binding,
        get: Box::new(move || {
            provider_credential_store::make(&get_secrets, &get_namespace, &get_binding)
                .get()
                .map_err(|cause| credential_error("get", cause))
        }),
        set: Box::new(move |value| {
            provider_credential_store::make(&set_secrets, &set_namespace, &set_binding)
                .set(value)
                .map_err(|cause| credential_error("set", cause))
        }),
        remove: Box::new(move || {
            provider_credential_store::make(&remove_secrets, &remove_namespace, &remove_binding)
                .remove()
                .map_err(|cause| credential_error("remove", cause))
        }),
    }
}

/// `layer`.
pub fn layer(services: ProviderHostServices) -> ProviderHost {
    let ProviderHostServices {
        paths,
        settings,
        background_policy,
        secrets,
        lifecycle_events,
        track_agent,
        manifest,
    } = services;
    let attachments_dir = paths.attachments_dir.clone();
    ProviderHost {
        paths,
        settings,
        // The host asks synchronously and this daemon runs one thread, so waiting here for a
        // settings read could stop the server; an answer that is not there yet counts as no.
        should_run_background_work: Box::new(move |scope| {
            match serde_json::from_value::<BackgroundScope>(scope.clone()) {
                Ok(scope) => {
                    let answer = background_policy
                        .should_run_scope_work(&scope)
                        .now_or_never();
                    if answer.is_none() {
                        tracing::warn!("Skipped background work: the policy had no answer yet.");
                    }
                    answer.unwrap_or(false)
                }
                Err(error) => {
                    tracing::warn!(%error, "Not a background scope.");
                    false
                }
            }
        }),
        await_server_ready: lifecycle_events
            .map(|events| async move { events.await_ready().await }.boxed()),
        resolve_attachment_path: Box::new(move |attachment: &Value| {
            let attachment: ChatAttachment = serde_json::from_value(attachment.clone()).ok()?;
            resolve_attachment_path(&attachments_dir, &attachment)
        }),
        // The resolver only reads file metadata, so it finishes on its first poll.
        resolve_extracted_text_path: Some(Box::new(|path| {
            document_text::resolve_extracted_text_path(path)
                .now_or_never()
                .flatten()
        })),
        track_agent,
        credentials: Box::new(move |namespace, binding_id| {
            credentials(&secrets, namespace, binding_id)
        }),
        compatibility: Some(Arc::new(move |driver, version| {
            let current = match &manifest {
                Some(manifest) => manifest,
                None => BUNDLED_MODEL_MANIFEST.as_ref().ok()?,
            };
            provider_compatibility(current, driver, Some(version)).map(|advisory| {
                CompatibilityAdvisory {
                    status: advisory.status,
                    recommended_version: advisory.recommended_version,
                    recommended_range: advisory.recommended_range,
                }
            })
        })),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests {
    use futures::StreamExt;
    use serde_json::json;

    use super::*;
    use crate::background::{background_policy, host_power_monitor};
    use crate::server_lifecycle_events;

    pub(crate) fn services_in(
        directory: &std::path::Path,
        lifecycle_events: Option<ServerLifecycleEvents>,
    ) -> ProviderHostServices {
        let at = |name: &str| directory.join(name).to_string_lossy().into_owned();
        let policy = background_policy::make(
            Arc::new(host_power_monitor::make(None)),
            Arc::new(|| std::future::ready(None).boxed()),
            Arc::new(|| 0),
        );
        ProviderHostServices {
            paths: ProviderHostPaths {
                cwd: at("cwd"),
                base_dir: at("base"),
                state_dir: at("state"),
                provider_status_cache_dir: at("status"),
                attachments_dir: at("attachments"),
            },
            settings: ProviderHostSettings {
                get: Box::new(|| Ok(json!({}))),
                with_snapshot: Box::new(|snapshot| Ok(snapshot.clone())),
                changes: futures::stream::empty().boxed(),
                subscribe: Box::new(|| Ok(futures::stream::empty().boxed())),
            },
            background_policy: Arc::new(policy),
            secrets: Arc::new(ServerSecretStore::open(directory.join("secrets")).expect("secrets")),
            lifecycle_events,
            track_agent: None,
            manifest: None,
        }
    }

    fn host_in(
        directory: &std::path::Path,
        lifecycle_events: Option<ServerLifecycleEvents>,
    ) -> ProviderHost {
        layer(services_in(directory, lifecycle_events))
    }

    #[tokio::test]
    async fn keeps_credentials_in_the_secret_store_under_the_binding() {
        let directory = tempfile::tempdir().expect("tempdir");
        let host = host_in(directory.path(), None);
        let first = (host.credentials)("cursor", "work");
        let same = (host.credentials)("cursor", "work");
        let other = (host.credentials)("cursor", "home");
        assert_eq!(first.binding, same.binding);
        assert_eq!(first.binding.owner, "t3");
        assert_ne!(first.binding.key, other.binding.key);
        (first.set)(b"secret").expect("set");
        assert_eq!((same.get)().expect("get"), Some(b"secret".to_vec()));
        assert_eq!((other.get)().expect("get"), None);
        (same.remove)().expect("remove");
        assert_eq!((first.get)().expect("get"), None);
    }

    #[tokio::test]
    async fn runs_no_background_work_without_an_active_client() {
        let directory = tempfile::tempdir().expect("tempdir");
        let host = host_in(directory.path(), None);
        let scope = json!({ "type": "vcs-status", "cwd": "/repo" });
        assert!(!(host.should_run_background_work)(&scope));
        assert!(!(host.should_run_background_work)(&json!("not a scope")));
        assert!(host.await_server_ready.is_none());
        assert!(host.track_agent.is_none());
    }

    #[tokio::test]
    async fn awaits_the_ready_event_and_applies_the_bundled_compatibility_policy() {
        let directory = tempfile::tempdir().expect("tempdir");
        let events = server_lifecycle_events::layer();
        let mut host = host_in(directory.path(), Some(events.clone()));
        let ready = host.await_server_ready.take().expect("lifecycle events");
        events.publish(json!({ "type": "ready" }));
        ready.await;

        let compatibility = host.compatibility.expect("compatibility");
        let bundled = BUNDLED_MODEL_MANIFEST.as_ref().expect("bundled manifest");
        assert_eq!(
            compatibility("codex", "0.100.0").map(|advisory| advisory.status),
            provider_compatibility(bundled, "codex", Some("0.100.0"))
                .map(|advisory| advisory.status)
        );
        assert_eq!(
            compatibility("codex", "0.100.0").map(|advisory| advisory.status),
            Some("broken".to_owned())
        );
    }

    #[tokio::test]
    async fn resolves_attachment_text_only_beside_an_extracted_sidecar() {
        let directory = tempfile::tempdir().expect("tempdir");
        let host = host_in(directory.path(), None);
        let resolve = host.resolve_extracted_text_path.as_ref().expect("resolver");
        let document = directory.path().join("report.docx");
        let path = document.to_string_lossy().into_owned();
        assert_eq!(resolve(&path), None);
        std::fs::write(format!("{path}.txt"), "text").expect("sidecar");
        assert_eq!(resolve(&path), Some(format!("{path}.txt")));
        assert_eq!((host.resolve_attachment_path)(&json!({})), None);
    }
}
