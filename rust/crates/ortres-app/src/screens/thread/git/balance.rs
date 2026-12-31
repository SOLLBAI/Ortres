//! Load balancing: a new thread of a project that is on several machines starts on the one with
//! the most room (`useDraftEnvironmentRouting.ts`, `useLoadBalancedEnvironment.ts`).

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use ortres_client::load_balancing::{
    HostResourcesSnapshot, LoadBalancingCandidate, choose_load_balanced_environment,
};
use serde_json::{Value, json};

use super::bar::{BranchBar, Shows};
use super::machine::Machines;
use crate::data::{Data, DataError};
use crate::live::commands::now_ms;
use crate::live::{self, Live};
use crate::screens::thread::composer::state::untouched_new_thread;

/// How long a machine has to say how busy it is (`AbortSignal.timeout(5_000)`).
const ANSWER_WITHIN: Duration = Duration::from_secs(5);

/// Asks all the machines at once; one that does not answer within `limit` counts as unknown.
async fn ask(
    data: Arc<Data>,
    candidates: Vec<(String, f64)>,
    limit: Duration,
) -> Vec<LoadBalancingCandidate> {
    let asked: Vec<_> = (candidates.into_iter())
        .map(|(environment_id, weight)| {
            let (asking, id) = (Arc::clone(&data), environment_id.clone());
            let answer = data.runtime().spawn(async move {
                let call = asking.call(Some(&id), "server.getHostResources", json!({}));
                let answer = tokio::time::timeout(limit, call).await;
                (answer, now_ms())
            });
            (environment_id, weight, answer)
        })
        .collect();
    let mut answers = Vec::with_capacity(asked.len());
    for (environment_id, weight, answer) in asked {
        let (answer, received_at) = match answer.await {
            Ok((answer, at)) => (answer.ok().and_then(Result::ok), Some(at)),
            Err(_) => (None, None),
        };
        answers.push(LoadBalancingCandidate {
            resources: answer.as_ref().and_then(resources),
            received_at,
            environment_id,
            weight,
        });
    }
    answers
}

/// `loadBalancingWeights`: 50 where none is set, and 0 keeps a machine for picking by hand.
fn weight(preferences: &Value, environment: &str) -> f64 {
    preferences["loadBalancingWeights"][environment]
        .as_f64()
        .unwrap_or(50.)
}

fn usable(provider: &Value) -> bool {
    provider["enabled"] != false
        && provider["installed"] != false
        && provider["status"] != "error"
        && provider["auth"]["status"] != "unauthenticated"
        && provider["availability"] != "unavailable"
}

/// The driver of the chosen provider instance, where the shown machine knows it.
fn driver_of<'a>(config: Option<&'a Value>, instance: Option<&str>) -> Option<&'a str> {
    let mut providers = config?["providers"].as_array()?.iter();
    let found = providers.find(|provider| provider["instanceId"].as_str() == instance)?;
    found["driver"].as_str()
}

/// Whether a thread for `driver` can run on the machine with `config`.
fn can_run(config: Option<&Value>, driver: Option<&str>) -> bool {
    let providers = config.and_then(|config| config["providers"].as_array());
    providers.into_iter().flatten().any(|provider| {
        usable(provider) && driver.is_none_or(|driver| provider["driver"] == driver)
    })
}

fn resources(answer: &Value) -> Option<HostResourcesSnapshot> {
    Some(HostResourcesSnapshot {
        sampled_at: answer["sampledAt"].as_i64()?,
        cpu_utilization: answer["cpuUtilization"].as_f64(),
        cpu_count: answer["cpuCount"].as_u64()?,
        available_memory_bytes: answer["availableMemoryBytes"].as_u64()?,
        total_memory_bytes: answer["totalMemoryBytes"].as_u64()?,
    })
}

/// The machines that may be picked, with their weights.
fn candidates(
    machines: &Machines,
    preferences: &Value,
    driver: Option<&str>,
    config: impl Fn(&str) -> Option<std::sync::Arc<Value>>,
) -> Vec<(String, f64)> {
    machines
        .list
        .iter()
        .filter(|machine| machine.project_id.is_some())
        .map(|machine| (machine.id.clone(), weight(preferences, &machine.id)))
        .filter(|(id, weight)| *weight > 0. && can_run(config(id).as_deref(), driver))
        .collect()
}

impl BranchBar {
    /// Asks the machines for their room, once for each project of an unsent thread.
    pub(super) fn balance(&mut self, cx: &mut Context<Self>) {
        if self.shows != Shows::Strip || self.machines.list.len() < 2 || !self.stays_free(cx) {
            return;
        }
        let Some(project) = self.place.project.as_ref().map(|it| it.id().to_owned()) else {
            return;
        };
        if self.balanced.as_deref() == Some(project.as_str()) {
            return;
        }
        let Some(live) = Live::get(cx) else {
            return;
        };
        let preferences = live.preferences().values().clone();
        if preferences["loadBalancingEnabled"] != true {
            return;
        }
        // Without a list of the providers yet, there is nothing to choose between.
        let Some(data) = live.data() else {
            return;
        };
        let config = |id: &str| data.environment(Some(id)).ok()?.server_config();
        let active = self.machines.active.clone();
        let Some(instance) = untouched_new_thread(&active, cx) else {
            return;
        };
        let driver = driver_of(config(&active).as_deref(), instance.as_deref()).map(str::to_owned);
        let candidates = candidates(&self.machines, &preferences, driver.as_deref(), config);
        if candidates.is_empty() {
            return;
        }
        self.balanced = Some(project.clone());
        live::run(
            cx,
            move |data| async move { Ok::<_, DataError>(ask(data, candidates, ANSWER_WITHIN).await) },
            move |this, answers, cx| {
                if let Ok(answers) = answers {
                    this.settle_balance(&project, &answers, cx);
                }
            },
        );
    }

    /// Nothing says yet where this thread runs: it was not sent, and no machine, branch or
    /// folder was picked for it.
    fn stays_free(&self, cx: &App) -> bool {
        let next = self.context.read(cx).new_thread();
        self.place.thread.is_none() && !next.machine_chosen && next.worktree_path.is_none()
    }

    fn settle_balance(
        &mut self,
        project: &str,
        answers: &[LoadBalancingCandidate],
        cx: &mut Context<Self>,
    ) {
        let Some(chosen) = choose_load_balanced_environment(answers, now_ms()) else {
            return;
        };
        let same = self
            .place
            .project
            .as_ref()
            .is_some_and(|it| it.id() == project);
        // A message begun meanwhile stays where it was typed.
        if !same
            || !self.stays_free(cx)
            || chosen == self.machines.active
            || untouched_new_thread(&self.machines.active, cx).is_none()
        {
            return;
        }
        let machine = self.machines.list.iter().find(|it| it.id == chosen);
        if let Some(project_id) = machine.and_then(|it| it.project_id.clone()) {
            self.move_to(&chosen, project_id, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};
    use ortres_client::store::Row;
    use tokio::sync::Notify;

    use super::super::machine::Machine;
    use super::*;
    use crate::data::{EnvironmentTransport, RpcFuture};
    use crate::screens::thread::composer::state::{Handover, open_new_thread};
    use crate::screens::thread::page::ThreadContext;
    use crate::shell::route::Route;

    /// How a machine answers when asked how busy it is.
    enum Answer {
        /// Only once the other machine was asked too.
        After(Arc<Notify>, f64),
        AndTell(Arc<Notify>, f64),
        Never,
    }

    struct Fake(Answer);

    fn busy(cpu: f64) -> Value {
        json!({ "sampledAt": 0, "cpuUtilization": cpu, "cpuCount": 8,
            "availableMemoryBytes": 8, "totalMemoryBytes": 16 })
    }

    impl EnvironmentTransport for Fake {
        fn status(&self) -> ConnectionStatus {
            ConnectionStatus::Connected
        }

        fn call(&self, _method: String, _payload: Value) -> RpcFuture<Value> {
            match &self.0 {
                Answer::After(asked, cpu) => {
                    let (asked, cpu) = (Arc::clone(asked), *cpu);
                    Box::pin(async move {
                        asked.notified().await;
                        Ok(busy(cpu))
                    })
                }
                Answer::AndTell(asked, cpu) => {
                    asked.notify_one();
                    let cpu = *cpu;
                    Box::pin(async move { Ok(busy(cpu)) })
                }
                Answer::Never => Box::pin(std::future::pending()),
            }
        }

        fn subscribe(&self, _method: String, _payload: Value) -> RpcFuture<RpcStream> {
            Box::pin(async { Err(RpcError::Disconnected) })
        }
    }

    #[gpui_kit::test]
    fn an_unsent_thread_moves_to_the_freer_machine_and_a_typed_one_stays(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_time()
            .build()
            .unwrap();
        let data = Data::new(runtime.handle(), || {});
        let asked = Arc::new(Notify::new());
        for (id, answer) in [
            ("a", Answer::After(Arc::clone(&asked), 0.9)),
            ("b", Answer::AndTell(asked, 0.1)),
            ("silent", Answer::Never),
        ] {
            data.add_transport(id, Arc::new(Fake(answer)), None);
        }
        // Asked one after another, `a` would wait in vain for `b` to be asked.
        let candidates = ["a", "b", "silent"].map(|id| (id.to_owned(), 50.));
        let limit = Duration::from_millis(500);
        let answers = runtime.block_on(ask(Arc::new(data), candidates.to_vec(), limit));
        let heard: Vec<bool> = answers.iter().map(|it| it.resources.is_some()).collect();
        assert_eq!(heard, [true, true, false]);

        let machine = |id: &str| Machine {
            id: id.to_owned(),
            label: id.to_owned(),
            primary: false,
            kind: String::new(),
            project_id: Some(format!("p-{id}")),
        };
        let settle = |cx: &mut TestAppContext| {
            let route = Route::parse("/new?project=p-a");
            let context = cx.new(|cx| ThreadContext::new(&route, cx));
            let bar = cx.new(|cx| BranchBar::new(context.clone(), Shows::Strip, cx));
            bar.update(cx, |bar, cx| {
                bar.place.project = Some(Row::from(json!({ "id": "p-a" })));
                bar.machines = Machines {
                    list: ["a", "b"].map(machine).to_vec(),
                    active: "a".to_owned(),
                };
                bar.settle_balance("p-a", &answers, cx);
            });
            cx.read(|cx| context.read(cx).new_thread().project_id.clone())
        };
        assert_eq!(settle(cx).as_deref(), Some("p-b"));

        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let typed = Handover {
                project: "p-a".to_owned(),
                prompt: "Fix it".to_owned(),
                contexts: Vec::new(),
                checkout: None,
            };
            open_new_thread(typed, window, cx);
        });
        assert_eq!(settle(cx).as_deref(), Some("p-a"));
    }

    #[test]
    fn a_machine_set_to_manual_or_without_the_agent_is_not_picked() {
        let machine = |id: &str| Machine {
            id: id.to_owned(),
            label: id.to_owned(),
            primary: false,
            kind: String::new(),
            project_id: Some(format!("p-{id}")),
        };
        let machines = Machines {
            list: ["a", "manual", "other", "out"].map(machine).to_vec(),
            active: "a".to_owned(),
        };
        let config = |id: &str| {
            let driver = if id == "other" { "cursor" } else { "codex" };
            let status = if id == "out" {
                "unauthenticated"
            } else {
                "authenticated"
            };
            Some(Arc::new(json!({ "providers": [{
                "instanceId": driver, "driver": driver, "enabled": true, "installed": true,
                "auth": { "status": status },
            }] })))
        };
        let preferences = json!({ "loadBalancingWeights": { "manual": 0, "a": 100 } });
        assert_eq!(
            candidates(&machines, &preferences, Some("codex"), config),
            [("a".to_owned(), 100.)]
        );
    }
}
