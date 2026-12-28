//! The `Workflows` service of one engine, as `make` returns it.

use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::{Core, DOWN, Done, Fault};
use crate::workflows::workflow_store::{json_text, json_value};
use crate::workflows::workflows::{
    Delivery, ListFilter, Reply, RunPredicate, SignalAddress, SignalOptions, SignalOutcome,
    StartOptions, StartResult, StoredValue, UnfinishedRun, WorkflowsService,
};

pub(super) struct Service {
    core: Arc<Core>,
}

impl Service {
    pub(super) fn new(core: Arc<Core>) -> Self {
        Self { core }
    }

    /// Runs what writes in the engine's scope: a caller going away leaves it to finish, and a
    /// closed engine writes nothing.
    fn owned<'a, T, W>(&self, work: impl FnOnce(Arc<Core>) -> W) -> Reply<'a, T>
    where
        T: Send + 'static,
        W: Future<Output = Done<T>> + Send + 'static,
    {
        let core = Arc::clone(&self.core);
        let work = work(Arc::clone(&core));
        async move {
            let done = core.scope.run(work).await;
            let done = done.unwrap_or_else(|| Err(Fault::input(DOWN)));
            done.map_err(Into::into)
        }
        .boxed()
    }

    fn read<'a, T, W>(&self, work: impl FnOnce(Arc<Core>) -> W) -> Reply<'a, T>
    where
        T: Send + 'a,
        W: Future<Output = Done<T>> + Send + 'a,
    {
        let work = work(Arc::clone(&self.core));
        async move { work.await.map_err(Into::into) }.boxed()
    }
}

impl WorkflowsService for Service {
    fn start<'a>(
        &'a self,
        workflow: &'a str,
        input: Value,
        options: StartOptions,
    ) -> Reply<'a, StartResult> {
        let workflow = workflow.to_owned();
        self.owned(|core| async move {
            core.start(&workflow, super::Payload::Raw(input), &options)
                .await
        })
    }

    fn signal<'a>(
        &'a self,
        address: SignalAddress,
        value: Value,
        options: SignalOptions,
    ) -> Reply<'a, SignalOutcome> {
        self.owned(|core| async move { core.signal(address, value, options).await })
    }

    fn answer<'a>(&'a self, run_id: &'a str, name: &'a str, value: Value) -> Reply<'a, ()> {
        let (run_id, name) = (run_id.to_owned(), name.to_owned());
        self.owned(|core| async move { core.answer(&run_id, &name, value).await })
    }

    fn resume<'a>(&'a self, run_id: &'a str) -> Reply<'a, ()> {
        let run_id = run_id.to_owned();
        self.owned(|core| async move { core.resume_run(&run_id, None).await })
    }

    fn cancel<'a>(&'a self, run_id: &'a str, reason: Option<&'a str>) -> Reply<'a, ()> {
        let (run_id, reason) = (run_id.to_owned(), reason.map(str::to_owned));
        self.owned(|core| async move { core.cancel(&run_id, reason.as_deref()).await })
    }

    fn get<'a>(&'a self, run_id: &'a str) -> Reply<'a, Value> {
        let run_id = run_id.to_owned();
        self.read(|core| async move { core.detail(&run_id).await })
    }

    fn list<'a>(&'a self, filter: Option<ListFilter>) -> Reply<'a, Vec<Value>> {
        self.read(|core| async move { core.list(filter).await })
    }

    fn wait_for<'a>(&'a self, run_id: &'a str, done: RunPredicate) -> Reply<'a, Value> {
        let run_id = run_id.to_owned();
        self.read(|core| async move { core.wait_while_open(&run_id, done).await })
    }

    fn questions<'a>(&'a self) -> Reply<'a, Vec<Value>> {
        self.read(|core| async move { core.questions().await })
    }

    fn unfinished<'a>(&'a self) -> BoxFuture<'a, Vec<UnfinishedRun>> {
        self.core.unfinished_or_none().boxed()
    }

    fn hooks<'a>(&'a self) -> Reply<'a, Vec<Value>> {
        self.read(|core| async move {
            Ok((core.hooks.iter())
                .map(|hook| {
                    json!({
                        "workflow": core.registered[hook.at].name,
                        "name": hook.name,
                        "path": Core::hook_path(&hook.hook_id, &hook.token),
                    })
                })
                .collect())
        })
    }

    fn deliver<'a>(&'a self, delivery: Delivery) -> Reply<'a, Option<StartResult>> {
        self.owned(|core| async move { core.deliver(delivery).await })
    }

    fn stored<'a>(&'a self, prefix: &'a str) -> Reply<'a, Vec<StoredValue>> {
        let prefix = prefix.to_owned();
        self.read(|core| async move {
            (core.key_values.list(&prefix).await?)
                .into_iter()
                .map(|(key, value)| {
                    Ok(StoredValue {
                        key,
                        value: json_value(&value)?,
                    })
                })
                .collect()
        })
    }

    fn store_set<'a>(&'a self, key: &'a str, value: Value) -> Reply<'a, ()> {
        let key = key.to_owned();
        self.owned(|core| async move { Ok(core.key_values.set(&key, &json_text(&value)?).await?) })
    }

    fn store_delete<'a>(&'a self, key: &'a str) -> Reply<'a, ()> {
        let key = key.to_owned();
        self.owned(|core| async move { Ok(core.key_values.delete(&key).await?) })
    }

    fn watch(&self) -> BoxStream<'static, Value> {
        self.core.reader.watch()
    }

    fn counts(&self) -> BoxStream<'static, Value> {
        self.core.reader.counts()
    }

    fn sweep<'a>(&'a self) -> Reply<'a, ()> {
        self.owned(|core| async move { core.sweep().await })
    }
}
