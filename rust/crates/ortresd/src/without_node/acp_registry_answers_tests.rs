//! The refusals are those of `rust-acp-without-node-golden.ts`.

use futures::future::ready;
use futures::stream;
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::make;
use pretty_assertions::assert_eq;

use super::*;
use crate::provider::built_in_drivers::tests::{acp_agent, no_name, registry};
use crate::provider::drivers::antigravity_driver::driver_tests::{Fixture, soon};
use crate::provider::provider_instance_registry::Scope;
use crate::server_settings_codec::patch::decode_server_patch;
use crate::server_update_settings::Update;
use crate::without_node::acp_registry_catalog::tests::{Home, golden, unpacking_agent, until_gone};
use crate::without_node::new_database;
use crate::without_node::session_instances::tests::providers;

/// With one instance, `lab`.
struct Asked {
    answer: AnswerHere,
    coordinator: AcpRegistryRuntimeCoordinator,
    settings: SettingsService,
    home: Home,
    _fixture: Fixture,
    _scope: Scope,
}

impl Asked {
    /// Without `config`, `lab` is of a provider that is no ACP agent.
    async fn new(config: impl FnOnce(&Home) -> Option<Value>, settings: Value) -> Self {
        let home = Home::new();
        let catalog = Arc::new(home.offline_catalog());
        let fixture = Fixture::new();
        let (driver, entry) = match config(&home) {
            // Off, so that nothing looks for it on its own.
            Some(config) => (
                acp_agent(&fixture, Arc::clone(&catalog) as _),
                json!({ "driver": "acpRegistry", "enabled": false, "config": config }),
            ),
            None => (
                no_name(&fixture).0,
                json!({ "driver": "noname", "enabled": false }),
            ),
        };
        let (services, scope) = registry(driver, entry).await;
        let (_, registered) = watch::channel(Some(Arc::new(providers(services.registry))));
        let state_dir = home.path.join("userdata");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(state_dir.join("settings.json"), settings.to_string()).unwrap();
        let database = state_dir.join("statev2.sqlite");
        new_database::ensure(&database, &mut |_| {}).unwrap();
        let settings = SettingsService::open(&state_dir, database).unwrap();
        let coordinator = make();
        Self {
            answer: answer_here(catalog, coordinator.clone(), registered, settings.clone()),
            coordinator,
            settings,
            home,
            _fixture: fixture,
            _scope: scope,
        }
    }

    /// `lab` would start a program that is not there.
    async fn missing() -> Self {
        let config = json!({ "source": "local", "commandPath": "gone" });
        Self::new(|_| Some(config), json!({})).await
    }

    async fn ask(&self, tag: &str, payload: Value) -> Answer {
        soon((self.answer)(tag, &payload).unwrap()).await
    }
}

fn open(operation: &str, instance: &str) -> Value {
    json!({ "operationId": operation, "instanceId": instance, "cwd": "/work" })
}

fn lease(id: &str, agent: &str) -> Value {
    json!({ "leaseId": id, "agentId": agent })
}

#[tokio::test]
async fn refuses_an_instance_as_node_does() {
    let golden = &golden()["management"];
    let asked = Asked::missing().await;
    let about = |instance: &str| json!({ "instanceId": instance });
    let nobody = asked.ask("acpManagementInstance", about("nobody")).await;
    assert_eq!(nobody.as_ref(), Ok(&golden["unknown"]));
    let nobody = asked.ask("acpManagementOpen", open("a", "nobody")).await;
    assert_eq!(nobody.as_ref(), Ok(&golden["openUnknown"]));
    let gone = asked.ask("acpManagementOpen", open("b", "lab")).await;
    assert_eq!(gone.as_ref(), Ok(&golden["openRefused"]));

    let lab = asked.ask("acpManagementInstance", about("lab")).await;
    let lab = lab.unwrap();
    assert_eq!(lab["driver"], "acpRegistry");
    let names =
        |value: &Value| -> Vec<String> { value.as_object().unwrap().keys().cloned().collect() };
    assert_eq!(names(&lab), names(&golden["instance"]));

    let closed = asked.ask("acpManagementClose", json!({ "operationId": "nobody" }));
    assert_eq!(closed.await.as_ref(), Ok(&golden["closeUnknown"]));

    let plain = Asked::new(|_| None, json!({})).await;
    let mut refused = golden["plain"].clone();
    refused["refused"]["message"] =
        json!("Provider instance lab does not expose ACP session management.");
    let answer = plain.ask("acpManagementInstance", about("lab")).await;
    assert_eq!(answer, Ok(refused));
}

#[tokio::test]
async fn keeps_what_an_operation_needs_until_its_close() {
    let config = |home: &Home| Some(unpacking_agent(&home.program("tool.exe")));
    let asked = Asked::new(config, json!({})).await;
    let opened = asked.ask("acpManagementOpen", open("a", "lab")).await;
    let opened = opened.unwrap();
    assert_eq!(opened["authMethodId"], "login");
    assert_eq!(opened["spawn"]["command"], asked.home.program("tool.exe"));
    let folder = if cfg!(windows) { "TEMP" } else { "TMPDIR" };
    let folder = opened["spawn"]["env"][folder].as_str().unwrap();
    assert!(std::fs::exists(folder).unwrap());
    assert_eq!(
        asked.ask("acpManagementOpen", open("a", "lab")).await,
        Err(defect("ACP operation a is already open"))
    );

    let page = |operation: &str| {
        json!({
            "operationId": operation,
            "instanceId": "lab",
            "action": { "elicitationId": "e", "url": "https://sign-in.test/", "message": "Go" },
        })
    };
    let unknown = asked.ask("acpManagementUrlAuth", page("closed")).await;
    assert_eq!(
        unknown.as_ref(),
        Ok(&golden()["management"]["urlAuthUnknown"])
    );
    let waiting = async {
        while asked.coordinator.get_url_auth_action("lab").await.is_none() {
            tokio::task::yield_now().await;
        }
    };
    let accepted = json!({ "instanceId": "lab", "elicitationId": "e" });
    let accept = async {
        waiting.await;
        asked.coordinator.accept_url_authentication(&accepted).await
    };
    let asking = asked.ask("acpManagementUrlAuth", page("a"));
    assert_eq!(tokio::join!(asking, accept), (Ok(json!(true)), true));

    let close = async {
        while asked.coordinator.get_url_auth_action("lab").await.is_none() {
            tokio::task::yield_now().await;
        }
        let operation = json!({ "operationId": "a" });
        asked.ask("acpManagementClose", operation).await
    };
    let asking = asked.ask("acpManagementUrlAuth", page("a"));
    let closed = tokio::join!(asking, close);
    assert_eq!(closed, (Ok(json!(false)), Ok(Value::Null)));
    until_gone(folder).await;
}

#[tokio::test]
async fn lends_an_agent_that_nobody_uses_for_its_removal() {
    let used = json!({ "providerInstances": {
        "lab": { "driver": "acpRegistry", "enabled": false, "config": { "agentId": "cline" } },
    } });
    let asked = Asked::new(|_| None, used).await;
    for (id, agent, reason) in [
        ("a", "cline", AGENT_IN_USE),
        ("b", "../alpha", "The agent has an invalid id"),
    ] {
        let refused = asked
            .ask("acpRegistryUninstallLease", lease(id, agent))
            .await;
        assert_eq!(refused, Err(defect(reason)), "{agent}");
    }
    let lent = asked.ask("acpRegistryUninstallLease", lease("c", "alpha"));
    assert_eq!(lent.await, Ok(Value::Null));
    let id = json!({ "leaseId": "c" });
    let renewed = asked.ask("acpRegistryUninstallLeaseRenew", id.clone());
    assert_eq!(renewed.await, Ok(json!(true)));
    // An instance that is added meanwhile waits for the end of the removal.
    let added = json!({ "providerInstances": {
        "new": { "driver": "acpRegistry", "enabled": false, "config": { "agentId": "alpha" } },
    } });
    let update = Update {
        patch: decode_server_patch(&added).unwrap(),
        instance_mutation: None,
    };
    let mut adding = Box::pin(asked.settings.update(update));
    assert!((&mut adding).now_or_never().is_none());
    assert!(asked.settings.get().await.is_ok());
    assert!((&mut adding).now_or_never().is_none());
    let released = asked.ask("acpRegistryUninstallLeaseRelease", id.clone());
    assert_eq!(released.await, Ok(Value::Null));
    let renewed = asked.ask("acpRegistryUninstallLeaseRenew", id);
    assert_eq!(renewed.await, Ok(json!(false)));
    soon(adding).await.unwrap();
    let refused = asked.ask("acpRegistryUninstallLease", lease("f", "alpha"));
    assert!(refused.await.is_err());

    // What a client just prepared stays for the instance that it is about to add.
    let prepared = json!({ "leaseId": "d", "preparedAgentId": "beta" });
    let lent = asked.ask("acpRegistryPrepareLease", lease("d", "beta"));
    assert_eq!(lent.await, Ok(Value::Null));
    let released = asked.ask("acpRegistryPrepareLeaseRelease", prepared);
    assert_eq!(released.await, Ok(Value::Null));
    let refused = asked.ask("acpRegistryUninstallLease", lease("e", "beta"));
    assert_eq!(refused.await, Err(defect(AGENT_IN_USE)));
}

#[tokio::test]
async fn keeps_other_changes_of_sessions_out_during_a_delete() {
    let asked = Asked::missing().await;
    let id = json!({ "leaseId": "a" });
    let lent = asked.ask("acpManagementDeleteLease", id.clone()).await;
    assert_eq!(lent, Ok(Value::Null));
    let change = || {
        asked
            .coordinator
            .with_session_mutation(|| async { Ok::<_, ()>("changed") })
    };
    assert!(change().now_or_never().is_none());
    let released = asked.ask("acpManagementDeleteLeaseRelease", id).await;
    assert_eq!(released, Ok(Value::Null));
    assert_eq!(soon(change()).await, Ok("changed"));
}

#[tokio::test]
async fn resolves_the_agents_of_threads() {
    let asked = Asked::missing().await;
    let of = |settings: Value| json!({ "settings": settings, "cwd": "/work", "environment": {} });
    let tool = unpacking_agent(&asked.home.program("tool.exe"));
    let found = asked.ask("orchestrationAgentResolve", of(tool)).await;
    let agent = &found.unwrap()["agent"];
    assert_eq!(agent["agent"]["id"], "antigravity-acp");
    assert_eq!(agent["spawn"]["cwd"], "/work");
    let gone = of(json!({ "source": "local", "commandPath": "gone" }));
    let detail = "Local ACP executable is not available on this environment's PATH.";
    assert_eq!(
        asked.ask("orchestrationAgentResolve", gone).await,
        Ok(json!({ "error": { "reason": "runner_unavailable", "detail": detail } }))
    );
    let unreadable = asked.ask("orchestrationAgentResolve", json!({})).await;
    assert!(unreadable.is_err());
}

#[tokio::test]
async fn takes_what_the_agents_of_threads_tell() {
    let asked = Asked::missing().await;
    let commands = json!({ "slashCommands": [{ "name": "review" }], "skills": [] });
    let configuration = json!({ "models": [], "currentModelId": null, "configOptions": [] });
    let action = json!({ "elicitationId": "e", "url": "https://sign-in.test/", "message": "Go" });
    let events = json!({ "events": [
        { "_tag": "NativeEvent", "event": {}, "threadId": null },
        { "_tag": "Unknown" },
        { "_tag": "AvailableCommands", "instanceId": "lab", "commands": commands },
        { "_tag": "LiveConfiguration", "instanceId": "lab", "configuration": configuration },
        { "_tag": "UrlAuthAction", "instanceId": "lab", "action": action },
    ] });
    let told = asked.ask("orchestrationAgentEvents", events).await;
    assert_eq!(told, Ok(Value::Null));
    let coordinator = &asked.coordinator;
    assert_eq!(
        coordinator.get_available_commands("lab").await,
        Some(commands)
    );
    assert_eq!(
        coordinator.get_live_configuration("lab").await,
        Some(configuration)
    );
    soon(async {
        while coordinator.get_url_auth_action("lab").await.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await;

    let withdrawn = json!({ "_tag": "UrlAuthAction", "instanceId": "lab", "action": null });
    let events = json!({ "events": [withdrawn] });
    asked.ask("orchestrationAgentEvents", events).await.unwrap();
    soon(async {
        while coordinator.get_url_auth_action("lab").await.is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn waits_until_the_agent_was_asked_what_it_can_do() {
    let checking = json!({
        "message": "Checking ACP authentication, models, and commands in the background...",
    });
    let first = json!({ "message": "Checking ACP Registry agent readiness..." });
    let asked = json!({ "nativeSessions": { "canList": true } });
    let failed = json!({ "message": "The agent failed" });
    let now = |snapshot: &Value| ready(snapshot.clone()).boxed();
    let idle = watch::Sender::new(0);
    for end in [&asked, &failed] {
        let changes = stream::iter([checking.clone(), end.clone()]).chain(stream::pending());
        let known = checked(changes.boxed(), now(&first), idle.subscribe()).await;
        assert_eq!(known.as_ref(), Some(end));
        let known = checked(stream::pending().boxed(), now(end), idle.subscribe()).await;
        assert_eq!(known.as_ref(), Some(end));
    }
    let closed = checked(stream::empty().boxed(), now(&checking), idle.subscribe()).await;
    assert_eq!(closed.as_ref(), Some(&checking));
    let slow = checked(stream::pending().boxed(), now(&checking), idle.subscribe()).await;
    assert_eq!(slow, None);
}

/// A live session that reports its models takes the message away.
#[tokio::test(start_paused = true)]
async fn follows_the_probe_and_not_its_message() {
    let live = json!({ "status": "ready" });
    let asked = json!({ "nativeSessions": { "canList": true } });
    let probes = watch::Sender::new(1);
    let (publish, published) = tokio::sync::mpsc::unbounded_channel();
    let changes = stream::unfold(published, |mut published| async move {
        published.recv().await.map(|status| (status, published))
    });
    let now = ready(live.clone()).boxed();
    let known = checked(changes.boxed(), now, probes.subscribe());
    let ending = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        publish.send(asked.clone()).unwrap();
        probes.send_replace(0);
    };
    let (known, ()) = tokio::join!(known, ending);
    assert_eq!(known, Some(asked.clone()));

    // More models are still looked for, and what the agent can do is known.
    let running = watch::Sender::new(1);
    let now = ready(asked.clone()).boxed();
    let known = checked(stream::pending().boxed(), now, running.subscribe()).await;
    assert_eq!(known, Some(asked));

    // The probe found nothing.
    let ends = watch::Sender::new(1);
    let now = ready(live.clone()).boxed();
    let known = checked(stream::pending().boxed(), now, ends.subscribe());
    let ending = async { ends.send_replace(0) };
    let (known, _) = tokio::join!(known, ending);
    assert_eq!(known, Some(live));
}
