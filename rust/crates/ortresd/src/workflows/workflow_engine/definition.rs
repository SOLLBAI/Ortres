//! What the engine reads and calls of a `WorkflowDefinition`. Its code may run elsewhere: a
//! workflow file's values are JavaScript's.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::workflows::step_services::InStep;
use crate::workflows::triggers::{OpenedTrigger, ScheduleTrigger, Trigger, WebhookRequest};
use crate::workflows::workflow::ask_kinds::{
    AskKinds, DefinitionServices, RunEnd, RunHandler, WorkflowDefinition, layer_definition,
};
use crate::workflows::workflow::{Cause, SchemaError, text};
use crate::workflows::workflow_runtime::Definition;

#[derive(Debug, Clone)]
pub enum EngineTrigger {
    Schedule(ScheduleTrigger),
    Webhook { name: String },
    Opened(OpenedTrigger),
}

impl EngineTrigger {
    /// The id its last look is kept under; a webhook has none.
    pub(super) fn id(&self) -> Option<&str> {
        match self {
            Self::Schedule(trigger) => Some(&trigger.id),
            Self::Opened(trigger) => Some(&trigger.id),
            Self::Webhook { .. } => None,
        }
    }
}

/// Beside [`Definition`], which the runtime reads its name and version by.
pub trait EngineDefinition: Send + Sync + 'static {
    fn resume_after(&self) -> &[Duration];
    fn triggers(&self) -> Vec<EngineTrigger>;
    fn asks(&self) -> &AskKinds;
    /// Named pools with how many steps may run in each at once.
    fn pools(&self) -> std::collections::HashMap<String, usize> {
        std::collections::HashMap::new()
    }
    fn has_on_end(&self) -> bool;
    /// `payload` as the journal keeps it, or why the value does not fit.
    fn encode_payload(&self, input: Value) -> BoxFuture<'static, Result<Value, String>>;
    /// The hook's own `key` of a request. The error is why it could not be read.
    fn hook_key(
        &self,
        hook: &str,
        request: &Value,
    ) -> BoxFuture<'static, Result<Option<String>, String>>;
    /// `layerDefinition`: the body and its steps.
    fn layer(&self, services: DefinitionServices) -> RunHandler;
    /// `onEnd`, with the payload as the journal keeps it.
    fn on_end(
        &self,
        input: Value,
        end: RunEnd,
        services: InStep,
    ) -> BoxFuture<'static, Result<(), Cause>>;
}

impl<P: 'static, A: 'static> Definition for Arc<WorkflowDefinition<P, A>> {
    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> f64 {
        self.version as f64
    }
}

/// A definition whose values are this server's own.
impl<P, A> EngineDefinition for Arc<WorkflowDefinition<P, A>>
where
    P: Clone + Send + Sync + Serialize + DeserializeOwned + 'static,
    A: Send + Sync + 'static,
{
    fn resume_after(&self) -> &[Duration] {
        &self.resume_after
    }

    fn triggers(&self) -> Vec<EngineTrigger> {
        (self.triggers.iter())
            .map(|trigger| match trigger {
                Trigger::Schedule { trigger, .. } => EngineTrigger::Schedule(trigger.clone()),
                Trigger::Webhook { trigger, .. } => EngineTrigger::Webhook {
                    name: trigger.name.clone(),
                },
                Trigger::Opened { trigger, .. } => EngineTrigger::Opened(trigger.clone()),
            })
            .collect()
    }

    fn asks(&self) -> &AskKinds {
        &self.asks
    }

    fn pools(&self) -> std::collections::HashMap<String, usize> {
        self.pools.clone()
    }

    fn has_on_end(&self) -> bool {
        self.on_end.is_some()
    }

    fn encode_payload(&self, input: Value) -> BoxFuture<'static, Result<Value, String>> {
        let decoded = self.payload.decode(&input);
        let encoded = decoded.and_then(|input| self.payload.encode(&input));
        std::future::ready(encoded.map_err(|error: SchemaError| text(&error.into()))).boxed()
    }

    fn hook_key(
        &self,
        hook: &str,
        request: &Value,
    ) -> BoxFuture<'static, Result<Option<String>, String>> {
        let key = self.triggers.iter().find_map(|trigger| match trigger {
            Trigger::Webhook { trigger, .. } if trigger.name == hook => trigger.key.as_ref(),
            _ => None,
        });
        let read = match key {
            None => Ok(None),
            Some(key) => WebhookRequest::deserialize_value(request).map(|request| key(&request)),
        };
        std::future::ready(read).boxed()
    }

    fn layer(&self, services: DefinitionServices) -> RunHandler {
        layer_definition(Arc::clone(self), services)
    }

    fn on_end(
        &self,
        input: Value,
        end: RunEnd,
        services: InStep,
    ) -> BoxFuture<'static, Result<(), Cause>> {
        let Some(on_end) = self.on_end.clone() else {
            return std::future::ready(Ok(())).boxed();
        };
        let input = self.payload.decode(&input);
        async move { on_end(input?, end, services).await }.boxed()
    }
}

impl WebhookRequest {
    fn deserialize_value(request: &Value) -> Result<Self, String> {
        serde_json::from_value(request.clone())
            .map_err(|error| text(&SchemaError::from(error).into()))
    }
}
