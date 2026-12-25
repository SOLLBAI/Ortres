//! Port of `packages/provider-pi/src/server/adapter.ts` lines 4522–4666 (#2610): the driver that
//! creates the adapter. The question of `rpiv-ask-user-question` and the dialog answer are in
//! `server_adapter_extension_ui`.

use std::collections::HashMap;
use std::sync::Arc;

use super::pi_thinking_levels::make_pi_adapter_v2;
use super::{PiAdapterServices, PiAdapterV2Options};
use crate::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use crate::provider_core::server_driver::ProviderDriverCreateInput;
use crate::provider_core::server_inference_gateway::InferenceGatewayAccess;
use crate::provider_core::server_instance_environment::merge_provider_instance_environment;
use crate::provider_core::server_provider_adapter::ProviderAdapterV2;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use crate::provider_pi::server_flavor::PiFlavor;
use crate::provider_pi::settings::PiSettings;
pub use crate::server_adapter_extension_ui::{pi_ask_user_single_select_question, pi_ui_response};
use crate::server_gateway::make_pi_gateway_source;
use crate::server_rpc::host_platform;

/// `PiAdapterV2DriverEnv`.
#[derive(Clone)]
pub struct PiAdapterV2DriverEnv {
    pub adapter: PiAdapterServices,
    pub continuation_requests: ProviderContinuationRequests,
    pub gateway_access: Option<InferenceGatewayAccess>,
    /// `HostProcess.Environment`.
    pub host_environment: HashMap<String, String>,
    /// `HostProcess.HomeDirectory`.
    pub home: String,
}

/// `createPiAdapterV2Driver(flavor).create`. Nothing in it can fail here, so it has no
/// `ProviderAdapterDriverCreateError`.
pub fn create_pi_adapter_v2(
    flavor: &PiFlavor,
    input: &ProviderDriverCreateInput<PiSettings>,
    env: &PiAdapterV2DriverEnv,
) -> Arc<dyn ProviderAdapterV2> {
    make_pi_adapter_v2(
        adapter_options(flavor, input, env, host_platform()),
        env.adapter.clone(),
    )
}

fn adapter_options(
    flavor: &PiFlavor,
    input: &ProviderDriverCreateInput<PiSettings>,
    env: &PiAdapterV2DriverEnv,
    platform: &str,
) -> PiAdapterV2Options {
    PiAdapterV2Options {
        instance_id: input.instance_id.clone(),
        gateway: Some(make_pi_gateway_source(
            &input.instance_id,
            &env.adapter.host.provider_status_cache_dir,
            env.gateway_access.clone(),
        )),
        settings: PiSettings {
            enabled: input.enabled,
            ..input.config.clone()
        },
        environment: merge_provider_instance_environment(
            Some(&provider_instance_variables(&input.environment)),
            &env.host_environment,
            &env.home,
            platform,
        ),
        linked_to_inference_server: input.inference_server_id.is_some(),
        driver_kind: Some(flavor.driver_kind.to_owned()),
        default_binary: Some(flavor.binary_name.to_owned()),
        continuation_requests: Some(env.continuation_requests.clone()),
    }
}
