#![allow(dead_code, clippy::type_complexity)]
//! The services of the Codex driver for when ortresd owns the provider instances. Until then
//! [`crate::provider::codex_adapter_v2::node_host`] makes the adapter alone.

use std::sync::{Arc, Mutex, PoisonError};

use ortres_provider::provider_core::server_driver_snapshot::DriverSnapshotServices;
use ortres_provider::provider_core::server_model_catalog::ProviderCatalog;
use ortres_shared::agent_scope::AgentScopeShape;

use super::codex_driver::{CodexDriverEnv, live_chat_gpt_models, watch_directory};
use crate::preview::port_scanner::discovery::PortDiscovery;
use crate::provider::codex_adapter_v2::WatchCommandStops;
use crate::provider::codex_adapter_v2::create::{CodexAdapterV2DriverEnv, create_codex_adapter_v2};
use crate::provider::codex_app_server_client_factory::LayerAppServerClientFactory;
use crate::provider::codex_managed_runtime::{
    CodexManagedRuntimeServices, make_codex_managed_runtime,
};
use crate::provider::event_ndjson_logger::EventNdjsonLogger;
use crate::provider::provider_compatibility::CompatibilityAdvisory;
use crate::reset_credit_coordinator::ResetCreditCoordinator;
use crate::text_generation::claude_text_generation::CliTextGenerationServices;

/// What the server gives the Codex driver. The drivers share all of it but `managed_runtime`.
pub struct CodexDriverServices {
    /// Also carries the host, the gateway and the app-server launcher of the driver itself.
    pub adapter: CodexAdapterV2DriverEnv,
    pub snapshot: DriverSnapshotServices,
    pub refresh_model_catalog: Arc<dyn Fn() + Send + Sync>,
    pub current_model_catalog: Arc<dyn Fn() -> Option<ProviderCatalog> + Send + Sync>,
    pub reset_credits: Arc<ResetCreditCoordinator>,
    pub compatibility: Arc<dyn Fn(&str) -> Option<CompatibilityAdvisory> + Send + Sync>,
    pub text_generation: CliTextGenerationServices,
    pub managed_runtime: CodexManagedRuntimeServices,
}

pub fn codex_driver_env(services: CodexDriverServices) -> CodexDriverEnv {
    let adapter = services.adapter;
    CodexDriverEnv {
        snapshot: services.snapshot,
        codex: adapter.codex.clone(),
        host_environment: adapter.host_environment.clone(),
        platform: adapter.platform.clone(),
        gateway: adapter.gateway.clone(),
        refresh_model_catalog: services.refresh_model_catalog,
        current_model_catalog: services.current_model_catalog,
        reset_credits: services.reset_credits,
        compatibility: services.compatibility,
        text_generation: services.text_generation,
        chat_gpt_models: Arc::new(live_chat_gpt_models),
        watch: Arc::new(watch_directory),
        create_codex_adapter_v2: create_codex_adapter_v2(adapter),
        make_codex_managed_runtime: make_codex_managed_runtime(services.managed_runtime),
    }
}

/// How sessions start their app-servers, and hear that a command of theirs ended.
pub fn codex_processes(
    ports: &Arc<PortDiscovery>,
    agent_scope: Arc<dyn AgentScopeShape>,
    native_event_logger: Option<EventNdjsonLogger>,
) -> (Arc<LayerAppServerClientFactory>, WatchCommandStops) {
    let (tracked, watched) = (Arc::clone(ports), Arc::clone(ports));
    let factory = LayerAppServerClientFactory {
        native_event_logger,
        agent_scope,
        track_agent: Box::new(move || {
            let agent = Mutex::new(Some(tracked.track_agent()));
            Box::new(move || {
                drop(agent.lock().unwrap_or_else(PoisonError::into_inner).take());
            })
        }),
    };
    let watch: WatchCommandStops =
        Arc::new(move |watcher| watched.watch_agent_command_stops(watcher));
    (Arc::new(factory), watch)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "codex_driver_env_tests.rs"]
mod tests;
