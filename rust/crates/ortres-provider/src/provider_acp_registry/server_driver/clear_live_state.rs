#![allow(
    clippy::result_large_err,
    reason = "the registry's error type is shared with the probe and carries the TypeScript fields"
)]

//! Port of `packages/provider-acp-registry/src/server/driver.ts` lines 1136–1292: sign-in and the
//! agent's own sessions and model providers, each dropping what it makes stale.

use std::collections::HashMap;
use std::sync::Arc;

use futures::FutureExt;
use tokio::sync::watch;

use super::InstanceState;
use crate::provider_acp_registry::server_auth::{
    AcpAuthStartups, AcpRegistryAuthOptions, AcpRegistryAuthServices, make_acp_registry_auth,
};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::{
    AcpRegistryManagementInput, AcpRegistryOperationError, SetProviderRequest,
};
use crate::provider_acp_registry::server_probe::management_timeout::{
    AcpRegistryListProvidersResult, AcpRegistryListSessionsResult, delete_acp_registry_session,
    disable_acp_registry_provider, list_acp_registry_providers, list_acp_registry_sessions,
    logout_acp_registry, set_acp_registry_provider,
};
use crate::provider_core::server_driver_snapshot::DriverSnapshot;
use crate::provider_core::server_provider_auth_flow::{Controller, ProviderAuthScope};
use crate::settings::AcpRegistrySettings;

async fn refresh(state: &InstanceState, snapshot: &DriverSnapshot<AcpRegistrySettings>) {
    if let Err(error) = snapshot.try_refresh().await {
        (state.env.snapshot.log_error)(&format!("{error:?}"));
    }
}

/// `auth`: the sign-in controller, whose `invalidate` also forgets what the account reported.
#[derive(Clone)]
pub struct AcpRegistryAuthController {
    pub controller: Controller,
    state: Arc<InstanceState>,
    snapshot: DriverSnapshot<AcpRegistrySettings>,
}

impl AcpRegistryAuthController {
    pub async fn invalidate(&self) {
        self.controller.invalidate().await;
        self.state.authentication.set(false);
        self.state.clear_live_state().await;
        self.state.invalidate_enrichment_cache().await;
        refresh(&self.state, &self.snapshot).await;
    }
}

pub(crate) fn make_auth_controller(
    state: &Arc<InstanceState>,
    snapshot: &DriverSnapshot<AcpRegistrySettings>,
    scope: &ProviderAuthScope,
) -> AcpRegistryAuthController {
    let on_changed = {
        let (state, snapshot) = (Arc::clone(state), Arc::clone(snapshot));
        Arc::new(move |authenticated: bool| {
            let (state, snapshot) = (Arc::clone(&state), Arc::clone(&snapshot));
            async move {
                state.authentication.set(authenticated);
                if !authenticated {
                    state.clear_live_state().await;
                }
                state.invalidate_enrichment_cache().await;
                refresh(&state, &snapshot).await;
            }
            .boxed()
        })
    };
    let controller = make_acp_registry_auth(
        AcpRegistryAuthOptions {
            instance_id: state.instance_id.clone(),
            settings: state.settings.clone(),
            cwd: state.env.cwd.clone(),
            environment: state.environment.clone(),
            on_changed,
        },
        AcpRegistryAuthServices {
            catalog: Arc::clone(&state.env.catalog),
            runtimes: Arc::clone(&state.env.auth_runtimes),
            pty: state.env.pty.clone(),
            coordinator: state
                .env
                .runtime_coordinator
                .clone()
                .map(|coordinator| Arc::new(coordinator) as Arc<dyn AcpAuthStartups>),
        },
        scope,
    );
    AcpRegistryAuthController {
        controller,
        state: Arc::clone(state),
        snapshot: Arc::clone(snapshot),
    }
}

use crate::provider_acp_registry::server_probe::session_pages::AcpRegistrySessionPages;

/// `acpSessionManagement`.
#[derive(Clone)]
pub struct AcpRegistrySessionManagementService {
    state: Arc<InstanceState>,
    session_pages: Arc<AcpRegistrySessionPages>,
}

impl AcpRegistrySessionManagementService {
    pub(crate) fn new(state: Arc<InstanceState>) -> Self {
        Self {
            state,
            session_pages: Arc::new(AcpRegistrySessionPages::new()),
        }
    }

    fn input(&self, cwd: &str) -> AcpRegistryManagementInput {
        AcpRegistryManagementInput {
            instance_id: self.state.instance_id.clone(),
            settings: self.state.settings.clone(),
            cwd: cwd.to_owned(),
            environment: self.state.environment.clone(),
            model_discovery: None,
        }
    }

    /// `agent`: what the catalog starts the agent of this instance from.
    pub fn launch(&self) -> (&AcpRegistrySettings, &HashMap<String, String>) {
        (&self.state.settings, &self.state.environment)
    }

    /// How many probes of the agent run.
    pub fn probes(&self) -> watch::Receiver<usize> {
        self.state.probes.subscribe()
    }

    /// `providersChanged`.
    pub async fn providers_changed(&self) {
        self.state.invalidate_enrichment_cache().await;
    }

    pub async fn list_sessions(
        &self,
        cwd: &str,
        cursor: Option<&str>,
    ) -> Result<AcpRegistryListSessionsResult, AcpRegistryOperationError> {
        let services = self.state.probe_services();
        let input = self.input(cwd);
        self.session_pages
            .list(cwd, cursor, move |cursor| {
                let services = services.clone();
                let input = input.clone();
                async move { list_acp_registry_sessions(&services, &input, cursor.as_deref()).await }
            })
            .await
    }

    pub async fn delete_session(
        &self,
        cwd: &str,
        session_id: &str,
    ) -> Result<(), AcpRegistryOperationError> {
        delete_acp_registry_session(&self.state.probe_services(), &self.input(cwd), session_id)
            .await?;
        self.session_pages.forget_session(session_id);
        Ok(())
    }

    pub async fn list_providers(
        &self,
        cwd: &str,
    ) -> Result<AcpRegistryListProvidersResult, AcpRegistryOperationError> {
        list_acp_registry_providers(&self.state.probe_services(), &self.input(cwd)).await
    }

    pub async fn set_provider(
        &self,
        cwd: &str,
        provider: SetProviderRequest,
    ) -> Result<(), AcpRegistryOperationError> {
        set_acp_registry_provider(&self.state.probe_services(), &self.input(cwd), provider).await?;
        self.state.invalidate_enrichment_cache().await;
        Ok(())
    }

    pub async fn disable_provider(
        &self,
        cwd: &str,
        provider_id: &str,
    ) -> Result<(), AcpRegistryOperationError> {
        disable_acp_registry_provider(&self.state.probe_services(), &self.input(cwd), provider_id)
            .await?;
        self.state.invalidate_enrichment_cache().await;
        Ok(())
    }

    pub async fn logout(&self, cwd: &str) -> Result<(), AcpRegistryOperationError> {
        logout_acp_registry(&self.state.probe_services(), &self.input(cwd)).await?;
        self.state.authentication.set(false);
        self.state.invalidate_enrichment_cache().await;
        if let Some(coordinator) = &self.state.env.runtime_coordinator {
            coordinator
                .clear_available_commands(&self.state.instance_id)
                .await;
            coordinator
                .clear_live_configuration(&self.state.instance_id)
                .await;
        }
        Ok(())
    }
}
