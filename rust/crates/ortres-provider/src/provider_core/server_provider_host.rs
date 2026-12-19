#![allow(dead_code)]
#![allow(clippy::type_complexity)]
//! Port of `packages/provider-core/src/server/ProviderHost.ts`.

use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::Value;

use crate::provider_core::server_compatibility::ProviderCompatibilityLookup;
use crate::provider_core::server_errors::ProviderCredentialError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderHostPaths {
    pub cwd: String,
    pub base_dir: String,
    pub state_dir: String,
    pub provider_status_cache_dir: String,
    /// Where chat attachments are stored; agents that sandbox file reads must be granted it.
    pub attachments_dir: String,
}

/// The inline `binding` shape of `ProviderCredentials`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCredentialsBinding {
    pub owner: String,
    pub key: String,
}

pub struct ProviderCredentials {
    /// Instances whose bindings are equal share these credentials.
    pub binding: ProviderCredentialsBinding,
    pub get: Box<dyn Fn() -> Result<Option<Vec<u8>>, ProviderCredentialError> + Send + Sync>,
    pub set: Box<dyn Fn(&[u8]) -> Result<(), ProviderCredentialError> + Send + Sync>,
    pub remove: Box<dyn Fn() -> Result<(), ProviderCredentialError> + Send + Sync>,
}

pub type SettingsStream = BoxStream<'static, Value>;

/// The inline `settings` shape of `ProviderHost`.
pub struct ProviderHostSettings {
    pub get: Box<dyn Fn() -> Result<Value, String> + Send + Sync>,
    /// Runs the callback on a settings snapshot that no settings write can change until it finishes.
    pub with_snapshot: Box<dyn Fn(&Value) -> Result<Value, String> + Send + Sync>,
    pub changes: SettingsStream,
    /// Changes buffered from the moment the scoped subscription is acquired.
    pub subscribe: Box<dyn Fn() -> Result<SettingsStream, String> + Send + Sync>,
}

/// `ProviderHost`: the provider host service shape.
pub struct ProviderHost {
    pub paths: ProviderHostPaths,
    pub settings: ProviderHostSettings,
    pub should_run_background_work: Box<dyn Fn(&Value) -> bool + Send + Sync>,
    /// Completes once server startup finishes; first provider checks wait for it.
    pub await_server_ready: Option<BoxFuture<'static, ()>>,
    /// Absolute attachment path, or null if the ID does not resolve inside attachmentsDir.
    pub resolve_attachment_path: Box<dyn Fn(&Value) -> Option<String> + Send + Sync>,
    pub resolve_extracted_text_path: Option<Box<dyn Fn(&str) -> Option<String> + Send + Sync>>,
    /// Counts a running agent for local server discovery; the returned function stops it.
    pub track_agent: Option<Box<dyn Fn() -> Box<dyn Fn() + Send + Sync> + Send + Sync>>,
    pub credentials: Box<dyn Fn(&str, &str) -> ProviderCredentials + Send + Sync>,
    pub compatibility: Option<Arc<ProviderCompatibilityLookup>>,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use futures::StreamExt;
    use futures::executor::block_on;
    use serde_json::json;

    use super::*;
    use crate::provider_core::server_compatibility::CompatibilityAdvisory;

    fn paths() -> ProviderHostPaths {
        ProviderHostPaths {
            cwd: "/repo".to_owned(),
            base_dir: "/state".to_owned(),
            state_dir: "/state".to_owned(),
            provider_status_cache_dir: "/state/provider-status".to_owned(),
            attachments_dir: "/state/attachments".to_owned(),
        }
    }

    fn host_with(credentials_calls: Arc<AtomicUsize>) -> ProviderHost {
        ProviderHost {
            paths: paths(),
            settings: ProviderHostSettings {
                get: Box::new(|| Ok(json!({}))),
                with_snapshot: Box::new(|snapshot| Ok(snapshot.clone())),
                changes: futures::stream::iter(vec![json!({"changed": true})]).boxed(),
                subscribe: Box::new(|| Ok(futures::stream::empty().boxed())),
            },
            should_run_background_work: Box::new(|scope| scope == &json!("background")),
            await_server_ready: Some(Box::pin(async {})),
            resolve_attachment_path: Box::new(|attachment| {
                attachment
                    .get("id")
                    .and_then(Value::as_str)
                    .map(|id| format!("/state/attachments/{id}"))
            }),
            resolve_extracted_text_path: Some(Box::new(|path| {
                (path == "/state/attachments/a").then(|| "/tmp/a".to_owned())
            })),
            track_agent: Some(Box::new(|| {
                let stopped = Arc::new(AtomicBool::new(false));
                Box::new(move || {
                    stopped.store(true, Ordering::SeqCst);
                })
            })),
            credentials: Box::new(move |namespace, binding_id| {
                credentials_calls.fetch_add(1, Ordering::SeqCst);
                let namespace = namespace.to_owned();
                let binding_id = binding_id.to_owned();
                let stored = Arc::new(std::sync::Mutex::new(Some(b"secret".to_vec())));
                let get_stored = Arc::clone(&stored);
                let set_stored = Arc::clone(&stored);
                let remove_stored = Arc::clone(&stored);
                ProviderCredentials {
                    binding: ProviderCredentialsBinding {
                        owner: "t3".to_owned(),
                        key: format!("{binding_id}:{namespace}"),
                    },
                    get: Box::new(move || Ok(get_stored.lock().unwrap().clone())),
                    set: Box::new(move |value| {
                        *set_stored.lock().unwrap() = Some(value.to_vec());
                        Ok(())
                    }),
                    remove: Box::new(move || {
                        *remove_stored.lock().unwrap() = None;
                        Ok(())
                    }),
                }
            }),
            compatibility: Some(Arc::new(|provider, version| {
                Some(CompatibilityAdvisory {
                    status: "broken".to_owned(),
                    recommended_version: Some(format!("{provider}@{version}")),
                    recommended_range: None,
                })
            })),
        }
    }

    #[test]
    fn paths_keep_all_five_directories() {
        let paths = paths();
        assert_eq!(paths.cwd, "/repo");
        assert_eq!(paths.base_dir, "/state");
        assert_eq!(paths.state_dir, "/state");
        assert_eq!(paths.provider_status_cache_dir, "/state/provider-status");
        assert_eq!(paths.attachments_dir, "/state/attachments");
    }

    #[test]
    fn credentials_share_binding_and_run_get_set_remove() {
        let host = host_with(Arc::new(AtomicUsize::new(0)));
        let credentials = (host.credentials)("anthropic", "default");
        assert_eq!(credentials.binding.owner, "t3");
        assert_eq!(credentials.binding.key, "default:anthropic");
        assert_eq!((credentials.get)().expect("get"), Some(b"secret".to_vec()));
        (credentials.set)(b"new-secret").expect("set");
        assert_eq!(
            (credentials.get)().expect("get"),
            Some(b"new-secret".to_vec())
        );
        (credentials.remove)().expect("remove");
        assert_eq!((credentials.get)().expect("get"), None);
    }

    #[test]
    fn credentials_propagate_credential_errors() {
        let error = ProviderCredentialError {
            operation: "get".to_owned(),
            cause: None,
        };
        let credentials = ProviderCredentials {
            binding: ProviderCredentialsBinding {
                owner: "t3".to_owned(),
                key: "key".to_owned(),
            },
            get: Box::new({
                let error = error.clone();
                move || Err(error.clone())
            }),
            set: Box::new(|_| Ok(())),
            remove: Box::new(|| Ok(())),
        };
        assert_eq!((credentials.get)().expect_err("get error"), error);
    }

    #[test]
    fn settings_get_snapshot_changes_and_subscribe() {
        let host = host_with(Arc::new(AtomicUsize::new(0)));
        assert_eq!((host.settings.get)().expect("get"), json!({}));
        assert_eq!(
            (host.settings.with_snapshot)(&json!({"snapshot": 1})).expect("snapshot"),
            json!({"snapshot": 1})
        );
        let changed: Vec<Value> = block_on((host.settings.changes).collect());
        assert_eq!(changed, vec![json!({"changed": true})]);
        let subscribed = (host.settings.subscribe)().expect("subscribe");
        let subscribed_values: Vec<Value> = block_on(subscribed.collect());
        assert!(subscribed_values.is_empty());
    }

    #[test]
    fn background_work_and_attachment_resolution_follow_scope_and_id() {
        let host = host_with(Arc::new(AtomicUsize::new(0)));
        assert!((host.should_run_background_work)(&json!("background")));
        assert!(!(host.should_run_background_work)(&json!("other")));
        assert_eq!(
            (host.resolve_attachment_path)(&json!({"id": "a"})).as_deref(),
            Some("/state/attachments/a")
        );
        assert_eq!((host.resolve_attachment_path)(&json!({})), None);
        let resolve_text = host.resolve_extracted_text_path.as_ref().expect("resolver");
        assert_eq!(
            resolve_text("/state/attachments/a").as_deref(),
            Some("/tmp/a")
        );
        assert_eq!(resolve_text("/other"), None);
    }

    #[test]
    fn server_ready_tracking_and_compatibility_are_wired() {
        let host = host_with(Arc::new(AtomicUsize::new(0)));
        assert!(host.await_server_ready.is_some());
        let stop = (host.track_agent.as_ref().expect("track agent"))();
        stop();
        let compatibility = host.compatibility.as_ref().expect("compatibility");
        let advisory = compatibility("claude", "1.0.0").expect("advisory");
        assert_eq!(advisory.status, "broken");
        assert_eq!(
            advisory.recommended_version.as_deref(),
            Some("claude@1.0.0")
        );
    }
}
