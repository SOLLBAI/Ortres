#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use futures::stream::BoxStream;
use ortres_orchestration::provider_session_manager::{
    DetachProviderSessionInput, ForgetLoadedProviderThreadInput, OpenProviderSessionInput,
    ProviderSessionManagerV2Result, ProviderSessionManagerV2Shape, ReleaseProviderSessionInput,
    ReleaseUnlessBusyInput,
};
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use pretty_assertions::assert_eq;
use rusqlite::{Connection, params};
use serde_json::json;

use super::super::built_in_auth::BuiltInAuthInstances;
use super::super::built_in_drivers::tests::{antigravity, registry};
use super::super::claude_adapter_v2::claude_provider_capabilities_v2;
use super::super::drivers::antigravity_driver::driver_tests::{Fixture, soon};
use super::super::provider_auth_service::{
    ProviderAuthInstances, make_auth_service_before_sessions,
};
use super::super::provider_instance_registry_mutator::ProviderInstanceConfigMap;
use super::*;
use crate::project::project_service::test_fixture::{database, native_thread_created};

const NOW: &str = "2026-01-01T00:00:00.000Z";
const THREAD: &str = "thread";

type Managed<T> = BoxFuture<'static, ProviderSessionManagerV2Result<T>>;

/// Records what is stopped.
#[derive(Default)]
struct Sessions(Mutex<Vec<String>>);

impl Sessions {
    fn stopped(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    fn stop(&self, what: String) -> Managed<()> {
        self.0.lock().unwrap().push(what);
        std::future::ready(Ok(())).boxed()
    }
}

impl ProviderSessionManagerV2Shape for Sessions {
    fn shutdown(&self) -> BoxFuture<'static, ()> {
        panic!("unused shutdown")
    }

    fn open(
        &self,
        _: OpenProviderSessionInput,
    ) -> Managed<Arc<dyn ProviderAdapterV2SessionRuntime>> {
        panic!("unused open")
    }

    fn get(&self, _: &str) -> Managed<Option<Arc<dyn ProviderAdapterV2SessionRuntime>>> {
        panic!("unused get")
    }

    fn is_live(&self, _: &str) -> bool {
        panic!("unused isLive")
    }

    fn close(&self, _: &str) -> Managed<()> {
        panic!("unused close")
    }

    fn close_instance(&self, instance_id: &str) -> Managed<()> {
        self.stop(format!("instance {instance_id}"))
    }

    fn release(&self, input: ReleaseProviderSessionInput) -> Managed<()> {
        self.stop(input.provider_session_id)
    }

    fn detach(&self, _: DetachProviderSessionInput) -> Managed<()> {
        panic!("unused detach")
    }

    fn release_unless_busy(&self, _: ReleaseUnlessBusyInput) -> Managed<bool> {
        panic!("unused releaseUnlessBusy")
    }

    fn other_working_threads(&self, _: &str, _: &str) -> BoxFuture<'static, Vec<String>> {
        panic!("unused otherWorkingThreads")
    }

    fn forget_loaded_provider_thread(&self, _: ForgetLoadedProviderThreadInput) {
        panic!("unused forgetLoadedProviderThread")
    }

    fn subscribe_prompt_suggestion(&self, _: &str) -> BoxStream<'static, Option<Value>> {
        panic!("unused subscribePromptSuggestion")
    }
}

/// One thread with these sessions, as `(id, instance, status)`.
fn store(sessions: &[(&str, &str, &str)]) -> SqlClient {
    let connection = database();
    let thread = native_thread_created("project", THREAD)["payload"].to_string();
    connection
        .execute(
            "INSERT INTO orchestration_v2_projection_threads
               (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
                created_at, updated_at, payload_json)
             VALUES (?1, 'project', ?1, 'codex', 'full-access', 'default', ?2, ?2, ?3)",
            params![THREAD, NOW, thread],
        )
        .unwrap();
    for (id, instance_id, status) in sessions {
        let payload = json!({
            "id": id,
            "driver": "antigravity",
            "providerInstanceId": instance_id,
            "status": status,
            "cwd": "/workspace",
            "model": null,
            "capabilities": claude_provider_capabilities_v2(),
            "createdAt": NOW,
            "updatedAt": NOW,
            "lastError": null,
        });
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_sessions
                   (provider_session_id, provider, provider_instance_id, status, updated_at,
                    payload_json)
                 VALUES (?1, 'antigravity', ?2, ?3, ?4, ?5)",
                params![id, instance_id, status, NOW, payload.to_string()],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_session_bindings
                   (provider_session_id, thread_id) VALUES (?1, ?2)",
                params![id, THREAD],
            )
            .unwrap();
    }
    SqlClient::new(connection)
}

fn message(text: &str, sent_by_person: bool) -> TryHandlePromptCommandInput {
    TryHandlePromptCommandInput {
        instance_id: "lab".to_owned(),
        text: text.to_owned(),
        has_attachments: false,
        sent_by_person,
    }
}

fn disabled() -> Value {
    json!({ "driver": "antigravity", "enabled": false })
}

#[tokio::test]
async fn a_logout_message_stops_the_sessions_of_the_account_before_it_signs_out() {
    let fixture = Fixture::new();
    let (services, _scope) = registry(antigravity(&fixture), disabled()).await;
    let sessions = Arc::new(Sessions::default());
    let service =
        make_auth_service_before_sessions(Arc::new(BuiltInAuthInstances::new(services.registry)));
    let make = make_provider_auth(
        service.clone(),
        store(&[
            ("running", "lab", "running"),
            ("ended", "lab", "stopped"),
            ("of-another", "codex", "running"),
        ]),
    );
    let auth = make(Arc::clone(&sessions) as Arc<dyn ProviderSessionManagerV2Shape>);

    let prompt = auth.try_handle_prompt_command(message("Log me out, please", true));
    assert_eq!(soon(prompt).await, Ok(false));
    let by_an_agent = auth.try_handle_prompt_command(message("/logout", false));
    assert_eq!(
        soon(by_an_agent).await.unwrap_err(),
        "Only a person can sign out of a provider from chat. Sign out in Settings."
    );
    assert_eq!(sessions.stopped(), Vec::<String>::new());
    assert_eq!(service.session_stops("lab"), 0);

    // The fixture's agent is asked, and has no sign-out.
    let logout = auth.try_handle_prompt_command(message(" /logout ", true));
    assert_eq!(
        soon(logout).await.unwrap_err(),
        "This Antigravity version does not support sign-out. Update the provider."
    );
    assert_eq!(sessions.stopped(), ["running", "instance lab"]);
    assert_eq!(service.session_stops("lab"), 1);
}

#[tokio::test]
async fn a_database_that_cannot_be_read_is_not_a_thread_without_sessions() {
    let unreadable = SqlClient::new(Connection::open_in_memory().unwrap());
    let ids = ProviderAuthProjections::get_recovery_thread_ids(&unreadable, RecoveryKind::Runtime);
    assert_eq!(ids.await, None);
    let records = ProviderAuthProjections::get_thread_records(&unreadable, THREAD);
    assert_eq!(records.await, None);
}

#[tokio::test]
async fn an_instance_keeps_its_controller_until_it_is_replaced() {
    let fixture = Fixture::new();
    let (services, _scope) = registry(antigravity(&fixture), disabled()).await;
    let instances = BuiltInAuthInstances::new(Arc::clone(&services.registry));
    let controller = || instances.get_instance("lab").unwrap().auth.unwrap();
    let first = controller();
    assert!(Arc::ptr_eq(&first, &controller()));
    let listed = instances.list_instances().remove(0).auth.unwrap();
    assert!(Arc::ptr_eq(&first, &listed));

    let changed = json!({
        "driver": "antigravity",
        "enabled": false,
        "config": { "binaryPath": "/another/agy" },
    });
    let config = ProviderInstanceConfigMap::from_iter([("lab".to_owned(), changed)]);
    services.mutator.reconcile(config).await;
    assert!(!Arc::ptr_eq(&first, &controller()));
}
