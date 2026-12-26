//! Which provider thread an app thread has loaded in its session, and the calls that load one.

use std::sync::Arc;

use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2EnsureThreadInput;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2ResumeThreadInput,
};
use serde_json::Value;

use super::exposed_runtime::call;
use super::fibers::{Interrupt, Stopped};
use super::live_sessions::{LinkedEnvironments, SessionRuntime};
use super::manager::Manager;
use super::{ForgetLoadedProviderThreadInput, provider_thread_load_key};

type Loaded = Result<Value, Stopped<ProviderAdapterV2Error>>;

impl Manager {
    /// `isProviderThreadLoaded`
    fn is_provider_thread_loaded(
        &self,
        provider_session_id: &str,
        thread_id: &str,
        provider_thread_key: &str,
    ) -> bool {
        self.sessions.get(provider_session_id).is_some_and(|entry| {
            let loaded = entry.loaded_provider_thread_key_by_thread.get(thread_id);
            loaded.is_some_and(|key| key == provider_thread_key)
        })
    }

    /// `forgetProviderThreadLoaded`
    pub(super) fn forget_provider_thread_loaded(
        &self,
        runtime: &Arc<SessionRuntime>,
        thread_id: &str,
    ) {
        self.sessions.update_same(runtime, |entry| {
            entry.loaded_provider_thread_key_by_thread.remove(thread_id);
        });
    }

    /// `markProviderThreadLoaded`. Pass the setting read before a native load; cache hits
    /// (`NotConfigured`) keep the earlier record.
    fn mark_provider_thread_loaded(
        &self,
        provider_session_id: &str,
        thread_id: &str,
        provider_thread_key: &str,
        linked_environments: LinkedEnvironments,
    ) {
        self.sessions.update(provider_session_id, |entry| {
            (entry.loaded_provider_thread_key_by_thread)
                .insert(thread_id, provider_thread_key.to_owned());
            let recorded = &mut entry.linked_environments_by_thread;
            if linked_environments != LinkedEnvironments::NotConfigured
                && !recorded.contains(thread_id)
            {
                recorded.insert(thread_id, linked_environments);
            }
        });
    }

    /// `forgetLoadedProviderThread`: only the matching load, since a different key belongs to a
    /// later load of this thread.
    pub(super) fn forget_loaded_provider_thread(&self, input: &ForgetLoadedProviderThreadInput) {
        let Some(entry) = self.sessions.get(&input.provider_session_id) else {
            return;
        };
        let key = provider_thread_load_key(
            &entry.runtime,
            &input.provider_thread,
            Some(&input.model_selection),
            Some(&input.runtime_policy),
        );
        self.sessions.update_same(&entry.runtime, |entry| {
            let loaded = &mut entry.loaded_provider_thread_key_by_thread;
            if loaded.get(&input.thread_id) == Some(&key) {
                loaded.remove(&input.thread_id);
            }
        });
    }

    /// `ensureThread` of the exposed runtime.
    pub(super) async fn ensure_thread(
        self: Arc<Self>,
        runtime: Arc<SessionRuntime>,
        input: ProviderAdapterV2EnsureThreadInput,
        interrupt: Interrupt,
    ) -> Loaded {
        let thread_id = input.thread_id.clone();
        let model_selection = input.model_selection.clone();
        let runtime_policy = input.runtime_policy.clone();
        self.observe_attach(&runtime, &thread_id, &interrupt)
            .await?;
        let load = call(&runtime, |runtime| runtime.ensure_thread(input));
        let (loaded, linked_environments) = self.load_natively(load, &interrupt).await?;
        let key = provider_thread_load_key(
            &runtime,
            &loaded,
            Some(&model_selection),
            Some(&runtime_policy),
        );
        self.mark_provider_thread_loaded(
            &runtime.provider_session_id,
            &thread_id,
            &key,
            linked_environments,
        );
        Ok(loaded)
    }

    /// `resumeThread` of the exposed runtime. A thread with no app thread at all never comes here.
    pub(super) async fn resume_thread(
        self: Arc<Self>,
        runtime: Arc<SessionRuntime>,
        input: ProviderAdapterV2ResumeThreadInput,
        interrupt: Interrupt,
    ) -> Loaded {
        let app_thread_id = input.provider_thread["appThreadId"].as_str();
        let thread_id = (input.thread_id.clone())
            .or_else(|| app_thread_id.map(str::to_owned))
            .unwrap_or_default();
        let provider_thread = input.provider_thread.clone();
        let model_selection = input.model_selection.clone();
        let runtime_policy = input.runtime_policy.clone();
        let load_key = |provider_thread: &Value| {
            provider_thread_load_key(
                &runtime,
                provider_thread,
                model_selection.as_ref(),
                runtime_policy.as_ref(),
            )
        };
        let requested_key = load_key(&provider_thread);
        self.observe_attach(&runtime, &thread_id, &interrupt)
            .await?;
        let provider_session_id = &runtime.provider_session_id;
        let hold = self.hold_thread_loaded(provider_session_id, &thread_id, &provider_thread);
        interrupt.run(hold).await?;
        let unload = self.unload_for_linked_environments(&runtime, &thread_id, &provider_thread);
        interrupt.run(unload).await?;
        let (loaded, linked_environments) =
            if self.is_provider_thread_loaded(provider_session_id, &thread_id, &requested_key) {
                (provider_thread, LinkedEnvironments::NotConfigured)
            } else {
                let load = call(&runtime, |runtime| runtime.resume_thread(input));
                self.load_natively(load, &interrupt).await?
            };
        self.mark_provider_thread_loaded(
            provider_session_id,
            &thread_id,
            &load_key(&loaded),
            linked_environments,
        );
        Ok(loaded)
    }

    /// `forkThread` of the exposed runtime.
    pub(super) async fn fork_thread(
        self: Arc<Self>,
        runtime: Arc<SessionRuntime>,
        input: ProviderAdapterV2ForkThreadInput,
        interrupt: Interrupt,
    ) -> Loaded {
        let thread_id = input.target_thread_id.clone();
        let model_selection = input.model_selection.clone();
        let runtime_policy = input.runtime_policy.clone();
        self.observe_attach(&runtime, &thread_id, &interrupt)
            .await?;
        let load = call(&runtime, |runtime| runtime.fork_thread(input));
        let (loaded, linked_environments) = self.load_natively(load, &interrupt).await?;
        let key = provider_thread_load_key(
            &runtime,
            &loaded,
            model_selection.as_ref(),
            runtime_policy.as_ref(),
        );
        self.mark_provider_thread_loaded(
            &runtime.provider_session_id,
            &thread_id,
            &key,
            linked_environments,
        );
        Ok(loaded)
    }

    /// `loadNatively`: the setting is read before the adapter's call.
    async fn load_natively(
        &self,
        load: impl Future<Output = Result<Value, ProviderAdapterV2Error>> + Send,
        interrupt: &Interrupt,
    ) -> Result<(Value, LinkedEnvironments), Stopped<ProviderAdapterV2Error>> {
        let linked_environments = interrupt.run(self.read_linked_environments()).await?;
        let loaded = interrupt.attempt(load).await?;
        Ok((loaded, linked_environments))
    }
}
