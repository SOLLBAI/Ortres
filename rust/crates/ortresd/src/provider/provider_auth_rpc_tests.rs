#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream};
use ortres_orchestration::provider_session_manager::{
    ProviderSessionManagerV2Result, ReleaseProviderSessionInput,
};
use ortres_provider::provider_core::server_provider_auth_flow::{
    ProviderAuthMethodType, ProviderAuthStartOptions,
};
use ortres_store::recovery_thread_ids::RecoveryKind;
use pretty_assertions::assert_eq;
use tokio::sync::{OwnedMutexGuard, broadcast};

use super::super::codex_chat_gpt_auth::ChatGptReconnectProfile;
use super::super::provider_auth_service::{
    ProviderAuthController, ProviderAuthInstance, ProviderAuthInstances, ProviderAuthProjections,
    ProviderAuthSessions, make_provider_auth_service,
};
use super::*;

const INSTANCE: &str = "codex";
const SESSION: &str = "session-1";

type State = BoxFuture<'static, Result<ProviderAuthState, ProviderSetupError>>;

fn state(phase: &str) -> ProviderAuthState {
    ProviderAuthState {
        instance_id: INSTANCE.to_owned(),
        phase: phase.to_owned(),
        flow_id: None,
        authorization_url: None,
        expires_at: None,
        message: None,
        interaction: None,
        credential_owner: "t3".to_owned(),
        methods: None,
    }
}

#[derive(Default)]
struct Calls(Mutex<Vec<String>>);

impl Calls {
    fn add(&self, call: String) {
        self.0.lock().unwrap().push(call);
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

struct Controller(Arc<Calls>);

fn ready(phase: &str) -> State {
    std::future::ready(Ok(state(phase))).boxed()
}

impl ProviderAuthController for Controller {
    fn reconnect_profile(
        &self,
        method_id: String,
    ) -> Option<BoxFuture<'static, Result<Option<ChatGptReconnectProfile>, ProviderSetupError>>>
    {
        self.0.add(format!("reconnect {method_id:?}"));
        let found = (method_id == "saved").then(|| ChatGptReconnectProfile {
            client_id: "oaiapp_one".to_owned(),
            subject: None,
            email: Some(None),
            redirect_uri: None,
            connection_label: Some("Work".to_owned()),
            sharing_enabled: None,
            id_token_hint: None,
        });
        Some(std::future::ready(Ok(found)).boxed())
    }

    fn import_profile(
        &self,
        profile: ChatGptTransferredProfile,
        _stop_sessions: BoxFuture<'static, Result<(), ProviderSetupError>>,
        _held: OwnedMutexGuard<()>,
    ) -> Option<State> {
        self.0
            .add(format!("import {}", profile.registration.client_id));
        Some(ready("succeeded"))
    }

    fn start(&self, owner: String, options: ProviderAuthStartOptions) -> State {
        self.0.add(format!(
            "start {owner} {:?} {:?}",
            options.method_id, options.callback_mode
        ));
        ready("starting")
    }

    fn complete(&self, owner: String, flow_id: String, _callback_url: String) -> State {
        self.0.add(format!("complete {owner} {flow_id}"));
        ready("verifying")
    }

    fn cancel(&self, owner: String, flow_id: String) -> State {
        self.0.add(format!("cancel {owner} {flow_id}"));
        ready("cancelled")
    }

    fn logout(&self, _stop_sessions: BoxFuture<'static, Result<(), ProviderSetupError>>) -> State {
        self.0.add("logout".to_owned());
        ready("idle")
    }

    fn subscribe(&self, owner: &str) -> BoxStream<'static, ProviderAuthState> {
        self.0.add(format!("subscribe {owner}"));
        stream::iter([state("idle"), state("waiting")]).boxed()
    }
}

struct World {
    controller: Arc<dyn ProviderAuthController>,
    changes: broadcast::Sender<()>,
}

impl ProviderAuthInstances for World {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderAuthInstance> {
        (instance_id == INSTANCE).then(|| ProviderAuthInstance {
            instance_id: INSTANCE.to_owned(),
            auth: Some(Arc::clone(&self.controller)),
        })
    }

    fn list_instances(&self) -> Vec<ProviderAuthInstance> {
        self.get_instance(INSTANCE).into_iter().collect()
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        self.changes.subscribe()
    }
}

struct Empty;

impl ProviderAuthProjections for Empty {
    fn get_recovery_thread_ids(&self, _: RecoveryKind) -> BoxFuture<'static, Option<Vec<String>>> {
        std::future::ready(Some(Vec::new())).boxed()
    }

    fn get_thread_records(&self, _: &str) -> BoxFuture<'static, Option<Vec<Value>>> {
        std::future::ready(Some(Vec::new())).boxed()
    }
}

impl ProviderAuthSessions for Empty {
    fn release(
        &self,
        _: ReleaseProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        std::future::ready(Ok(())).boxed()
    }

    fn close_instance(&self, _: &str) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        std::future::ready(Ok(())).boxed()
    }
}

fn service() -> (ProviderAuthService, Arc<Calls>, Arc<World>) {
    let calls = Arc::new(Calls::default());
    let world = Arc::new(World {
        controller: Arc::new(Controller(Arc::clone(&calls))),
        changes: broadcast::channel(4).0,
    });
    let service = make_provider_auth_service(
        Arc::clone(&world) as Arc<dyn ProviderAuthInstances>,
        Arc::new(Empty),
        Arc::new(Empty),
    );
    (service, calls, world)
}

fn imported(change: impl FnOnce(&mut Value)) -> Value {
    let mut payload = json!({
        "instanceId": INSTANCE,
        "profile": {
            "registration": { "clientId": "oaiapp_one" },
            "credentials": {
                "clientId": "oaiapp_one",
                "accessToken": "access",
                "refreshToken": null,
                "idToken": "id",
                "issuer": "https://auth.openai.com",
                "expiresAt": 1,
                "earliestRefreshAt": null,
                "scopes": [],
                "subject": "user",
                "email": null,
            },
        },
    });
    change(&mut payload);
    payload
}

#[test]
fn reads_the_inputs_as_the_contract_decodes_them() {
    let start =
        read_start(&json!({ "instanceId": " codex ", "methodId": " chatgpt " })).expect("trimmed");
    assert_eq!(start.instance_id, "codex");
    assert_eq!(start.method_id.as_deref(), Some("chatgpt"));
    assert!(start.return_url.is_none() && start.callback_mode.is_none());
    for refused in [
        json!({}),
        json!({ "instanceId": "1codex" }),
        json!({ "instanceId": "codex", "methodId": null }),
        json!({ "instanceId": "codex", "methodId": "  " }),
        json!({ "instanceId": "codex", "callbackMode": "other" }),
        json!({ "instanceId": "codex", "returnUrl": 3 }),
    ] {
        assert!(read_start(&refused).is_none(), "{refused}");
    }
    // An emoji is two UTF-16 code units.
    let flow = |id: String| json!({ "instanceId": INSTANCE, "flowId": id });
    assert!(read_cancel(&flow("😀".repeat(64))).is_some());
    assert!(read_cancel(&flow(format!("{}a", "😀".repeat(64)))).is_none());
}

#[test]
fn reads_each_kind_of_sign_in_response() {
    let respond = |response: Value| {
        read_respond(&json!({
            "instanceId": INSTANCE, "flowId": "flow", "interactionId": "step",
            "response": response,
        }))
        .map(|input| input.response)
    };
    assert!(respond(json!({ "type": "browser", "action": "accept" })).is_some());
    assert!(
        respond(json!({ "type": "terminal", "data": "y", "size": { "cols": 80, "rows": 24 } }))
            .is_some()
    );
    assert!(respond(json!({ "type": "credentials", "values": { "key": "secret" } })).is_some());
    for refused in [
        json!({ "type": "browser", "action": "maybe" }),
        json!({ "type": "terminal", "data": "y", "size": { "cols": 0, "rows": 24 } }),
        json!({ "type": "terminal", "data": "y", "binary": null }),
        json!({ "type": "terminal", "data": "a".repeat(4_097) }),
        json!({ "type": "credentials", "values": { " key": "secret" } }),
        json!({ "type": "credentials", "values": { "key": 1 } }),
        json!({ "type": "other" }),
    ] {
        assert!(respond(refused.clone()).is_none(), "{refused}");
    }
}

#[test]
fn takes_an_imported_profile_only_with_every_token_the_contract_asks_for() {
    assert!(read_import_profile(&imported(|_| {})).is_some());
    for (key, value) in [
        ("accessToken", json!("")),
        ("idToken", json!("")),
        ("idToken", Value::Null),
        ("issuer", Value::Null),
        ("refreshToken", json!("a".repeat(16_385))),
    ] {
        let payload = imported(|payload| payload["profile"]["credentials"][key] = value);
        assert!(read_import_profile(&payload).is_none(), "{key}");
    }
}

#[test]
fn answers_a_state_with_the_keys_in_the_order_node_sends_them() {
    let mut given = state("starting");
    given.message = Some("Starting sign-in.".to_owned());
    given.methods = Some(vec![ProviderAuthMethod {
        id: "chatgpt".to_owned(),
        account_email: None,
        can_remove: None,
        name: "Sign in with ChatGPT".to_owned(),
        description: None,
        method_type: ProviderAuthMethodType::Agent,
    }]);
    assert_eq!(
        auth_state_value(&given).to_string(),
        r#"{"instanceId":"codex","phase":"starting","flowId":null,"authorizationUrl":null,"expiresAt":null,"message":"Starting sign-in.","methods":[{"id":"chatgpt","name":"Sign in with ChatGPT","description":null,"type":"agent"}],"interaction":null,"credentialOwner":"t3"}"#
    );
}

#[tokio::test]
async fn asks_the_controller_for_each_step_as_the_client_session() {
    let (service, calls, _world) = service();
    let start = read_start(&json!({ "instanceId": INSTANCE, "callbackMode": "client" }));
    let answered = start_call(&service, start.expect("input")).await;
    assert_eq!(answered["phase"], "starting");
    let complete = json!({ "instanceId": INSTANCE, "flowId": "flow", "callbackUrl": "http://x" });
    let input = read_complete(&complete).expect("input");
    assert_eq!(
        super::complete(&service, input, SESSION)
            .await
            .expect("state")["phase"],
        "verifying"
    );
    let input = (INSTANCE.to_owned(), "flow".to_owned());
    assert!(cancel(&service, input, SESSION).await.is_ok());
    assert!(logout(&service, INSTANCE.to_owned()).await.is_ok());
    assert_eq!(
        calls.take(),
        [
            "start session-1 None Some(\"client\")",
            "complete session-1 flow",
            "cancel session-1 flow",
            "logout",
        ]
    );
}

async fn start_call(service: &ProviderAuthService, input: ProviderAuthStartInput) -> Value {
    super::start(service, input, SESSION).await.expect("state")
}

fn setup_error_value(failure: Failure) -> String {
    match failure {
        Failure::Fail(error) => error.to_string(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn refuses_with_the_text_and_keys_of_a_provider_setup_error() {
    let (service, calls, _world) = service();
    let gone = logout(&service, "gone".to_owned()).await.expect_err("gone");
    assert_eq!(
        setup_error_value(gone),
        r#"{"_tag":"ProviderSetupError","instanceId":"gone","operation":"logout","detail":"This provider instance is no longer available."}"#
    );
    let input = read_respond(&json!({
        "instanceId": INSTANCE, "flowId": "flow", "interactionId": "step",
        "response": { "type": "browser", "action": "accept" },
    }))
    .expect("input");
    let refused = respond(&service, input, SESSION)
        .await
        .expect_err("no interaction");
    assert_eq!(
        setup_error_value(refused),
        r#"{"_tag":"ProviderSetupError","instanceId":"codex","operation":"respond","detail":"This provider does not accept this sign-in interaction."}"#
    );
    let input = (INSTANCE.to_owned(), "chatgpt".to_owned());
    let refused = remove_method(&service, input)
        .await
        .expect_err("no removal");
    assert_eq!(
        setup_error_value(refused),
        r#"{"_tag":"ProviderSetupError","instanceId":"codex","operation":"removeMethod","detail":"This provider does not support removing saved sign-in methods."}"#
    );
    assert!(calls.take().is_empty());
}

#[tokio::test]
async fn moves_a_chatgpt_profile_in_and_out() {
    let (service, calls, _world) = service();
    let input = (INSTANCE.to_owned(), "saved".to_owned());
    let found = reconnect_profile(&service, input).await.expect("profile");
    assert_eq!(
        found.to_string(),
        r#"{"clientId":"oaiapp_one","email":null,"connectionLabel":"Work"}"#
    );
    let input = (INSTANCE.to_owned(), " other ".to_owned());
    assert_eq!(
        reconnect_profile(&service, input).await.expect("none"),
        Value::Null
    );
    let input = read_import_profile(&imported(|_| {})).expect("input");
    let answered = import_profile(&service, input).await.expect("state");
    assert_eq!(answered["phase"], "succeeded");
    assert!(!answered.to_string().contains("access"));
    assert_eq!(
        calls.take(),
        [
            "reconnect \"saved\"",
            "reconnect \" other \"",
            "import oaiapp_one"
        ]
    );
}

#[tokio::test]
async fn follows_the_sign_in_states_of_the_controller() {
    let (service, calls, world) = service();
    let mut states = subscribe(&service, INSTANCE, SESSION);
    for phase in ["idle", "waiting"] {
        let chunk = states.next().await.expect("open").expect("state");
        assert_eq!(chunk[0]["phase"], phase);
    }
    assert_eq!(calls.take(), ["subscribe session-1"]);
    drop(states);
    assert_eq!(world.changes.receiver_count(), 0);
}

#[test]
fn refuses_to_send_an_address_that_is_not_a_sign_in_address() {
    let long = format!("https://host/{}", "a".repeat(16_384));
    for url in ["javascript:alert(1)", " https://host", long.as_str()] {
        let mut refused = state("waiting");
        refused.authorization_url = Some(url.to_owned());
        assert!(matches!(answer(Ok(refused)), Err(Failure::Die(_))), "{url}");
    }
    let mut allowed = state("waiting");
    allowed.authorization_url = Some("HTTPS://host/sign-in".to_owned());
    assert!(answer(Ok(allowed)).is_ok());
}
