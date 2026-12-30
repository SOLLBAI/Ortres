#![allow(dead_code)]
//! The provider instances as the threads of this process start sessions of them
//! (OrtresdProviderInstances.ts).

use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_provider_auth_flow::CredentialBinding;
use serde_json::Value;

use super::provider_answers::Providers;
use crate::provider::built_in_auth::BuiltInAuth;
use crate::provider::built_in_drivers::BuiltInDriverMembers;
use crate::provider::provider_instance_registry::{
    ProviderDriverCreateInput as LaunchInput, ProviderInstance,
};

/// An instance as it is now. No `Debug`: `launch` can hold secrets.
#[derive(Clone)]
pub struct SessionInstance {
    /// Its `driver_members` are [`BuiltInDriverMembers`].
    pub instance: ProviderInstance,
    /// What its adapter is made from, under the labels the instance has now.
    pub launch: ProviderDriverCreateInput<Value>,
    pub continuation_key: String,
    /// `None` for a provider without a sign-in in Ortres.
    pub auth: Option<BuiltInAuth>,
}

/// The answer to `orchestrationSignInChanging`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignInChange {
    pub changing: bool,
    /// The adapter says this one itself, in its own words.
    pub refuses_processes: bool,
    /// How often the sessions were stopped for a change. A session that saw another count before
    /// its start may have been missed by the last of them.
    pub stops: u64,
}

impl SessionInstance {
    /// `None`, with an error in the log, for a sign-in that nobody can ask whether it is changing.
    fn of((instance, launch): (ProviderInstance, LaunchInput)) -> Option<Self> {
        let members = instance
            .driver_members
            .downcast_ref::<BuiltInDriverMembers>();
        let read = members.map(|members| {
            let key = members.continuation_identity.continuation_key.clone();
            BuiltInAuth::of(members).map(|auth| (key, auth))
        });
        let Some(Ok((continuation_key, auth))) = read else {
            tracing::error!(
                instance_id = %instance.instance_id,
                driver = %instance.driver_kind,
                "Provider instance has a sign-in of an unknown type"
            );
            return None;
        };
        let launch = ProviderDriverCreateInput {
            instance_id: launch.instance_id,
            display_name: launch.display_name,
            accent_color: launch.accent_color,
            environment: launch.environment,
            enabled: launch.enabled,
            config: launch.config,
            inference_server_id: launch.inference_server_id,
        };
        Some(Self {
            instance,
            launch,
            continuation_key,
            auth,
        })
    }

    pub fn credential_binding(&self) -> Option<CredentialBinding> {
        self.auth.as_ref()?.credential_binding()
    }
}

impl Providers {
    pub fn session_instances(&self) -> Vec<SessionInstance> {
        let launched = self.instances.list_launched().into_iter();
        launched.filter_map(SessionInstance::of).collect()
    }

    pub fn session_instance(&self, instance_id: &str) -> Option<SessionInstance> {
        let launched = self.instances.list_launched().into_iter();
        let mut found = launched.filter(|(instance, _)| instance.instance_id == instance_id);
        found.next().and_then(SessionInstance::of)
    }

    pub async fn sign_in_change(&self, instance: &SessionInstance) -> SignInChange {
        let (changing, refuses_processes) = match &instance.auth {
            None => (false, false),
            Some(auth) => (
                auth.is_changing_credentials().await,
                auth.refuses_processes().await,
            ),
        };
        SignInChange {
            changing,
            refuses_processes,
            stops: self.auth.session_stops(&instance.instance.instance_id),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests {
    use std::sync::Arc;

    use futures::future::{FutureExt as _, ready};
    use futures::stream::{self, StreamExt as _};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::provider::built_in_auth::BuiltInAuthInstances;
    use crate::provider::built_in_drivers::tests::{antigravity, no_name, registry};
    use crate::provider::drivers::antigravity_driver::driver_tests::{Fixture, soon};
    use crate::provider::provider_auth_service::make_auth_service_before_sessions;
    use crate::provider::provider_instance_registry::ProviderInstanceRegistry;
    use crate::provider::provider_instance_registry_mutator::ProviderInstanceConfigMap;
    use crate::without_node::js_helper;
    use crate::without_node::provider_answers::tests::idle_registry;
    use crate::without_node::upkeep_answers::tests::idle_upkeep;

    pub(crate) fn providers(instances: Arc<dyn ProviderInstanceRegistry>) -> Providers {
        let sign_ins = BuiltInAuthInstances::new(Arc::clone(&instances));
        Providers {
            registry: idle_registry(),
            upkeep: idle_upkeep(&instances),
            js_helper: js_helper::tests::without_node(),
            instances,
            auth: make_auth_service_before_sessions(Arc::new(sign_ins)),
            forget_secrets: Arc::new(|| ready(()).boxed()),
            workspace_scan_directory: Arc::new(|cwd| ready(cwd).boxed()),
            usage_limit_sources: Arc::new(|| stream::empty().boxed()),
        }
    }

    #[tokio::test]
    async fn gives_the_launch_input_under_the_labels_of_now() {
        let fixture = Fixture::new();
        let (driver, _up) = no_name(&fixture);
        let variable = json!({ "name": "A", "value": "1", "sensitive": false });
        let entry = |name: &str| {
            json!({
                "driver": "noname",
                "enabled": false,
                "displayName": name,
                "environment": [variable],
                "inference": "local",
                "inferenceServerId": "rtx",
            })
        };
        let (services, _scope) = registry(driver, entry("Lab")).await;
        let providers = providers(services.registry);
        let first = providers.session_instance("lab").unwrap();
        assert_eq!(first.launch.display_name.as_deref(), Some("Lab"));
        assert_eq!(first.launch.environment, std::slice::from_ref(&variable));
        assert_eq!(first.launch.inference_server_id.as_deref(), Some("rtx"));
        assert!(first.launch.config.is_object());
        assert_eq!(first.continuation_key, "noname:instance:lab");
        assert_eq!(first.credential_binding(), None);
        assert!(providers.session_instance("another").is_none());

        let renamed = ProviderInstanceConfigMap::from_iter([("lab".to_owned(), entry("Other"))]);
        services.mutator.reconcile(renamed).await;
        let mut all = providers.session_instances();
        let second = all.remove(0);
        assert!(all.is_empty());
        assert_eq!(second.launch.display_name.as_deref(), Some("Other"));
        assert_eq!(second.launch.config, first.launch.config);
    }

    /// Nothing has been able to start a session, so the sign-out itself is reached, and refused by
    /// the fixture's agent.
    #[tokio::test]
    async fn counts_the_stops_of_a_change() {
        let fixture = Fixture::new();
        let off = json!({ "driver": "antigravity", "enabled": false });
        let (services, _scope) = registry(antigravity(&fixture), off).await;
        let providers = providers(services.registry);
        let instance = providers.session_instance("lab").unwrap();
        assert!(matches!(instance.auth, Some(BuiltInAuth::Antigravity(_))));
        let settled = |stops| SignInChange {
            changing: false,
            refuses_processes: false,
            stops,
        };
        assert_eq!(soon(providers.sign_in_change(&instance)).await, settled(0));
        let refused = soon(providers.auth.logout("lab")).await.unwrap_err();
        assert_eq!(refused.operation, "logout");
        assert_eq!(soon(providers.sign_in_change(&instance)).await, settled(1));
    }
}
