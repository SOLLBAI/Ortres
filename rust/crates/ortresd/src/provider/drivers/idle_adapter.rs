//! The adapter of driver tests that open no session.
#![allow(clippy::panic)]

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use ortres_provider::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
    ProviderSelectionTransitionInput, ProviderSelectionTransitionPlan,
};

pub struct IdleAdapter(pub &'static str);

impl ProviderAdapterV2 for IdleAdapter {
    fn instance_id(&self) -> &str {
        self.0
    }

    fn driver(&self) -> &str {
        self.0
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        panic!("no capabilities expected")
    }

    fn plan_selection_transition(
        &self,
        _input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        panic!("no selection expected")
    }

    fn open_session(
        &self,
        _input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        panic!("no session expected")
    }
}
