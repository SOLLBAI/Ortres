#![allow(dead_code)]

//! The Effect services an ACP provider's `makeXAdapterV2Driver` reads from its context: the
//! adapter's own, `AcpSessionRuntime.layer`, `ProviderEventLoggers` and `HostProcess`.

use std::collections::HashMap;
use std::sync::Arc;

use ortres_shared::node_runtime::SelfInvocation;
use serde_json::Value;

use super::AcpAdapterV2NativeLogging;
use super::acp_session_runtime_options::AcpSessionRuntimeLayer;
use super::make_acp_adapter_v2::AcpAdapterV2Services;
use crate::provider_acp::server_native_logging::{AcpNativeLogger, NativeEventWrite};
use crate::provider_core::server_instance_environment::{
    ProviderInstanceEnvironmentVariable, merge_provider_instance_environment,
};

#[derive(Clone)]
pub struct AcpDriverServices {
    pub adapter: AcpAdapterV2Services,
    pub session_runtime: AcpSessionRuntimeLayer,
    /// `ProviderEventLoggers.native`.
    pub native_events: Option<NativeEventWrite>,
    /// `resolveSelfInvocation()`.
    pub self_invocation: SelfInvocation,
    /// `HostProcess.Environment`.
    pub host_environment: HashMap<String, String>,
    pub home: String,
    /// `process.platform`.
    pub platform: String,
}

/// The `ProviderInstanceEnvironmentVariable`s among the values of a driver's `environment`.
pub fn provider_instance_variables(
    environment: &[Value],
) -> Vec<ProviderInstanceEnvironmentVariable> {
    environment
        .iter()
        .filter_map(|variable| {
            Some(ProviderInstanceEnvironmentVariable {
                name: variable["name"].as_str()?.to_owned(),
                value: variable["value"].as_str().map(str::to_owned),
                sensitive: variable["sensitive"].as_bool().unwrap_or(false),
            })
        })
        .collect()
}

impl AcpDriverServices {
    /// `mergeProviderInstanceEnvironment(environment, hostEnvironment)`; `environment` holds
    /// `ProviderInstanceEnvironmentVariable` values.
    pub fn merge_environment(&self, environment: &[Value]) -> HashMap<String, String> {
        merge_provider_instance_environment(
            Some(&provider_instance_variables(environment)),
            &self.host_environment,
            &self.home,
            &self.platform,
        )
    }

    /// `nativeLogging` with the logger of `makeAcpNativeLoggerFactory`.
    pub fn native_logging(
        &self,
        provider: &'static str,
    ) -> Arc<dyn Fn(&str) -> AcpAdapterV2NativeLogging + Send + Sync> {
        let native_events = self.native_events.clone();
        Arc::new(move |thread_id| {
            AcpNativeLogger::new(
                native_events.clone(),
                provider.to_owned(),
                thread_id.to_owned(),
            )
            .into_native_logging()
        })
    }
}
