use crate::methods::{Deferred, hand_back_because};
use futures::future::{BoxFuture, ready};
use ortres_orchestration::provider_session_manager::{
    ProviderSessionManagerV2Result, ReleaseProviderSessionInput,
};
use ortres_protocol::{Exit, Failure, Router, Session};
use ortres_store::recovery_thread_ids::RecoveryKind;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use super::super::{CANCEL, COMPLETE, LOGOUT, RECONNECT_PROFILE, SCOPE, START, SignIns};
use super::*;
use crate::node_calls::NodeCalls;
use crate::peer::rpc::SessionClient;
use crate::provider::codex_chat_gpt_auth::address::test_harness::{
    Harness, INSTANCE, ORIGIN, Storage, phase_of, within,
};
use crate::provider::provider_auth_service::{
    ProviderAuthInstance, ProviderAuthInstances, ProviderAuthProjections, ProviderAuthSessions,
    make_auth_service_before_sessions,
};

const ENVIRONMENT: &str = "00000000-0000-4000-8000-000000000001";
/// Who [`phase_of`] watches as.
const OWNER: &str = "owner";
const HOME: &str = "codex";
const WORK: &str = "codex_work";

fn request(tag: &str, payload: &Value) -> Value {
    json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] })
}

fn handed_back() -> Value {
    let Failure::Fail(error) = hand_back_because(Deferred::Unsupported) else {
        panic!("an unsupported answer is a typed error");
    };
    Exit::fail(error).encode()
}

struct Instances {
    owners: ChatGptOwners,
    changes: broadcast::Sender<()>,
}

impl ProviderAuthInstances for Instances {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderAuthInstance> {
        let auth = (self.owners)(instance_id)?;
        Some(ProviderAuthInstance {
            instance_id: instance_id.to_owned(),
            auth: Some(Arc::new(auth)),
        })
    }

    fn list_instances(&self) -> Vec<ProviderAuthInstance> {
        let ids = [HOME, WORK].into_iter();
        ids.filter_map(|id| self.get_instance(id)).collect()
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        self.changes.subscribe()
    }
}

/// A thread of each account, each with a turn that runs.
#[derive(Clone, Default)]
struct Threads(Arc<Mutex<Vec<String>>>);

impl Threads {
    fn stopped(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.0))
    }
}

impl ProviderAuthProjections for Threads {
    fn get_recovery_thread_ids(&self, _: RecoveryKind) -> BoxFuture<'static, Option<Vec<String>>> {
        ready(Some(vec![HOME.to_owned(), WORK.to_owned()])).boxed()
    }

    fn get_thread_records(&self, thread_id: &str) -> BoxFuture<'static, Option<Vec<Value>>> {
        let session = json!({
            "id": format!("session of {thread_id}"),
            "status": "running",
            "providerInstanceId": thread_id,
        });
        ready(Some(vec![session])).boxed()
    }
}

impl ProviderAuthSessions for Threads {
    fn release(
        &self,
        input: ReleaseProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        lock(&self.0).push(input.provider_session_id);
        ready(Ok(())).boxed()
    }

    fn close_instance(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        lock(&self.0).push(format!("rest of {instance_id}"));
        ready(Ok(())).boxed()
    }
}

struct Server {
    openai: Harness,
    own: OwnChatGpt,
    sign_ins: SignIns,
    threads: Threads,
    scope: Scope,
}

impl Server {
    async fn new() -> Self {
        let openai = Harness::make_for(INSTANCE, &Storage::new().await).await;
        let endpoints = Endpoints {
            discovery_url: Some(format!("{ORIGIN}/discovery")),
            resource: Some(format!("{ORIGIN}/v1")),
        };
        let own = OwnChatGpt::with(
            Arc::clone(&openai.storage.secrets),
            ENVIRONMENT,
            "http://localhost:7001",
            openai.services.client.clone(),
            Some(endpoints),
        );
        let scope = Scope::default();
        for instance_id in [HOME, WORK] {
            own.keep(instance_id, &scope).await.unwrap();
        }
        let instances = Instances {
            owners: own.owners(),
            changes: broadcast::Sender::new(4),
        };
        let service = make_auth_service_before_sessions(Arc::new(instances));
        let threads = Threads::default();
        assert!(service.run_sessions(Arc::new(threads.clone()), Arc::new(threads.clone())));
        let sign_ins = SignIns::default();
        assert!(sign_ins.own.service.set(service).is_ok());
        Self {
            openai,
            own,
            sign_ins,
            threads,
            scope,
        }
    }

    async fn ask_as(&self, id: Option<&str>, tag: &str, payload: &Value) -> Value {
        let client = SessionClient {
            scopes: Arc::new([SCOPE.to_owned()].into_iter().collect()),
            id: id.map(str::to_owned),
        };
        let node = Arc::new(NodeCalls::default());
        let router = self.sign_ins.routes(Router::new(), &client, &node);
        let mut session = Session::new(Arc::new(router), Vec::new());
        session.handle_value(&request(tag, payload));
        within(session.next()).await.encode()["exit"].take()
    }

    async fn ask(&self, tag: &str, payload: &Value) -> Value {
        self.ask_as(Some(OWNER), tag, payload).await
    }

    fn connection(&self, instance_id: &str) -> ChatGptAuth {
        self.own.owners()(instance_id).unwrap()
    }

    /// The flow of a sign-in that waits for its user.
    async fn start(&self, instance_id: &str) -> String {
        let payload = json!({ "instanceId": instance_id, "callbackMode": "client" });
        let started = self.ask(START, &payload).await;
        assert_eq!(started["_tag"], "Success", "{}", started["cause"]);
        let waiting = phase_of(&self.connection(instance_id), "waiting").await;
        waiting.flow_id.unwrap()
    }

    async fn sign_in(&mut self, instance_id: &str, email: &str) {
        self.openai.set_identity(&format!("user of {email}"), email);
        let flow_id = self.start(instance_id).await;
        let connection = self.connection(instance_id);
        let waiting = phase_of(&connection, "waiting").await;
        let callback_url: String = self.openai.prepare_callback(&waiting).into();
        let payload =
            json!({ "instanceId": instance_id, "flowId": flow_id, "callbackUrl": callback_url });
        let completed = self.ask(COMPLETE, &payload).await;
        assert_eq!(completed["_tag"], "Success", "{}", completed["cause"]);
        phase_of(&connection, "succeeded").await;
    }

    async fn email(&self, instance_id: &str) -> Option<String> {
        let saved = self.connection(instance_id).read().await.ok().unwrap();
        saved.and_then(|saved| saved.email)
    }
}

fn detail(exit: &Value) -> &Value {
    &exit["cause"][0]["error"]["detail"]
}

#[tokio::test(flavor = "multi_thread")]
async fn two_accounts_sign_in_and_one_signs_out_while_the_threads_of_both_run() {
    let mut server = Server::new().await;
    server.sign_in(HOME, "home@example.test").await;
    server.sign_in(WORK, "work@example.test").await;
    let email = server.email(HOME).await;
    assert_eq!(email.as_deref(), Some("home@example.test"));
    let email = server.email(WORK).await;
    assert_eq!(email.as_deref(), Some("work@example.test"));

    let reconnect = json!({ "instanceId": WORK, "methodId": "chatgpt" });
    let profile = server.ask(RECONNECT_PROFILE, &reconnect).await;
    assert_eq!(profile["value"]["email"], "work@example.test");

    server.threads.stopped();
    let signed_out = server.ask(LOGOUT, &json!({ "instanceId": WORK })).await;
    assert_eq!(signed_out["_tag"], "Success", "{}", signed_out["cause"]);
    assert_eq!(
        server.threads.stopped(),
        ["session of codex_work", "rest of codex_work"]
    );
    assert_eq!(server.email(WORK).await, None);
    let email = server.email(HOME).await;
    assert_eq!(email.as_deref(), Some("home@example.test"));
}

#[tokio::test(flavor = "multi_thread")]
async fn only_who_started_a_sign_in_cancels_it() {
    let server = Server::new().await;
    let flow_id = server.start(HOME).await;
    let cancel = json!({ "instanceId": HOME, "flowId": flow_id });
    let refused = server.ask_as(Some("another"), CANCEL, &cancel).await;
    assert_eq!(refused["_tag"], "Failure");
    phase_of(&server.connection(HOME), "waiting").await;

    let cancelled = server.ask(CANCEL, &cancel).await;
    assert_eq!(cancelled["value"]["phase"], "cancelled");
    assert_eq!(server.email(HOME).await, None);
    // The connection is free for the next one.
    server.start(HOME).await;
}

#[tokio::test]
async fn answers_for_instances_that_it_does_not_have() {
    let server = Server::new().await;
    let gone = json!({ "instanceId": "gone" });
    let refused = server.ask(START, &gone).await;
    assert_eq!(
        detail(&refused),
        "This provider instance is no longer available."
    );
    // Nobody could go on with a sign-in that has no owner.
    assert_eq!(server.ask_as(None, START, &gone).await, handed_back());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_ends_with_its_instance() {
    let server = Server::new().await;
    server.start(HOME).await;
    server.scope.close().await;
    assert!(server.own.owners()(HOME).is_none());
    within(server.own.settled()).await;
}
