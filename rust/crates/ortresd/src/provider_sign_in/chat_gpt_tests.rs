use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ortres_protocol::Session;
use pretty_assertions::assert_eq;
use tokio::task::JoinHandle;

use super::super::tests::{SharedAsks, World, handed_back, holds, request, session_asks, until};
use super::super::{IMPORT_PROFILE, LOGOUT, LOGOUT_ACP_REGISTRY, lock};
use super::*;
use crate::codex_chat_gpt_session_lock::set_lock_time;
use crate::provider::codex_chat_gpt_auth::address::test_harness::{
    Harness, INSTANCE, ORIGIN, Pause, Storage, http_client, json_response, within,
};
use crate::provider::codex_managed_token_broker::CodexChatGptAuthInput;
use crate::provider::provider_credential_store;

const SESSIONS: &str = "codex-chatgpt";
const REGISTRATIONS: &str = "codex-chatgpt-registration";
const MARKER: &str = "marker-of-a-token";

/// An ortresd over a secrets directory, and an identity provider that takes each refresh token
/// once.
struct Host {
    world: World,
    openai: Harness,
}

impl Host {
    async fn new() -> Self {
        let openai = Harness::make_for(INSTANCE, &Storage::new().await).await;
        {
            let mut openai = openai.openai();
            openai.grant_scope = "chatgpt.tokens.use.direct".to_owned();
            openai.live = Some(["refresh-0".to_owned()].into());
        }
        Self {
            world: World::new("node"),
            openai,
        }
    }

    fn directory(&self) -> &Path {
        self.openai.storage.secrets.directory()
    }

    fn store(&self, driver: &str) -> provider_credential_store::ProviderCredentialStore<'_> {
        provider_credential_store::make(&self.openai.storage.secrets, driver, INSTANCE)
    }

    fn write(&self, driver: &str, value: &Value) {
        let bytes = value.to_string();
        self.store(driver).set(bytes.as_bytes()).unwrap();
    }

    fn read(&self, driver: &str) -> Value {
        let saved = self.store(driver).get().unwrap();
        saved.map_or(Value::Null, |bytes| serde_json::from_slice(&bytes).unwrap())
    }

    fn lock_path(&self) -> PathBuf {
        let name = format!("{}.bin.lock", self.store(SESSIONS).key);
        self.directory().join(name)
    }

    async fn register(&self) -> (SharedAsks, JoinHandle<()>) {
        let client = self.openai.services.client.clone();
        register_in(&self.world, self.directory(), client).await
    }
}

/// Node's registration of the managed instance with this ortresd.
async fn register_in(
    world: &World,
    directory: &Path,
    client: ChatGptAuthClient,
) -> (SharedAsks, JoinHandle<()>) {
    let payload = json!({
        "registrationId": "one",
        "instanceId": INSTANCE,
        "secretsDirectory": directory,
        "environmentId": "00000000-0000-4000-8000-000000000001",
        "defaultReturnUrl": "http://localhost:7001/welcome",
    });
    let endpoints = Endpoints {
        discovery_url: Some(format!("{ORIGIN}/discovery")),
        resource: Some(format!("{ORIGIN}/v1")),
    };
    let stream = register_with(&world.sign_ins, payload, client, endpoints);
    let registered = world.serve("one", stream, Value::Null);
    until("the registration", || world.sign_ins.owns(INSTANCE)).await;
    registered
}

/// What Node gets for a request over the link.
async fn internal(sign_ins: &SignIns, tag: &str, payload: &Value) -> Value {
    let router = sign_ins.internal_routes(Router::new());
    let mut session = Session::new(Arc::new(router), Vec::new());
    session.handle_value(&request(tag, payload));
    let answer = within(session.next()).await;
    answer.encode()["exit"].take()
}

async fn access_of(sign_ins: &SignIns) -> Value {
    internal(sign_ins, ACCESS, &json!({ "registrationId": "one" })).await
}

fn expired_record() -> Value {
    json!({
        "clientId": "oaiapp_test",
        "accessToken": "access-0",
        "refreshToken": "refresh-0",
        "expiresAt": 0,
        "earliestRefreshAt": null,
        "scopes": ["chatgpt.tokens.use.direct"],
        "subject": "user-test",
        "email": "hidden@example.test",
        "idToken": "identity-test",
    })
}

/// JSON has one kind of number, `serde_json` has several.
fn plain(value: &Value) -> Value {
    match value {
        Value::Number(number) => json!(number.as_f64()),
        Value::Array(values) => values.iter().map(plain).collect(),
        Value::Object(fields) => {
            let fields = fields
                .iter()
                .map(|(name, value)| (name.clone(), plain(value)));
            Value::Object(fields.collect())
        }
        other => other.clone(),
    }
}

/// The Node side of the same cases is in `CodexChatGptRecords.test.ts`, which made what they
/// expect: each server reads what the other wrote and writes what the other can read.
#[tokio::test(flavor = "multi_thread")]
async fn renews_a_saved_connection_as_node_does() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/chatgpt_records/cases.json");
    let cases: Vec<Value> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(cases.len(), 4);
    for case in cases {
        let host = Host::new().await;
        if case["spent"] == true {
            host.openai.openai().live = Some([].into());
        }
        host.write(SESSIONS, &case["before"]["sessions"]);
        host.write(REGISTRATIONS, &case["before"]["registrations"]);
        host.register().await;
        let exit = access_of(&host.world.sign_ins).await;
        let result = if exit["_tag"] == "Success" {
            exit["value"].clone()
        } else {
            let error = &exit["cause"][0]["error"];
            json!({ "operation": error["operation"], "detail": error["detail"] })
        };
        let after = json!({
            "result": result,
            "sessions": host.read(SESSIONS),
            "registrations": host.read(REGISTRATIONS),
        });
        assert_eq!(plain(&after), plain(&case["after"]), "{}", case["name"]);
        host.world.sign_ins.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn renews_at_once_with_another_server_and_spends_one_token() {
    let host = Host::new().await;
    host.write(SESSIONS, &expired_record());
    host.register().await;
    // Another spelling of the directory shares no lock inside this process, as another process
    // does not.
    let other = World::new("node");
    let directory = host.directory().join(".");
    register_in(&other, &directory, host.openai.services.client.clone()).await;

    let pause = Pause::default();
    host.openai.openai().pause = Some(pause.clone());
    let release = async {
        within(pause.entered.notified()).await;
        assert!(host.lock_path().exists());
        pause.release.notify_one();
    };
    let (first, second, ()) = tokio::join!(
        access_of(&host.world.sign_ins),
        access_of(&other.sign_ins),
        release,
    );
    assert_eq!(first["value"]["accessToken"], "access-1");
    assert_eq!(first, second);
    {
        let openai = host.openai.openai();
        assert_eq!(openai.refreshes, 1);
        assert!(openai.refused.is_empty());
    }
    assert!(!host.lock_path().exists());
    host.world.sign_ins.close().await;
    other.sign_ins.close().await;
}

/// The new token is lost with the process that asked for it, in Node as here: see the same test
/// in `CodexChatGptRecords.test.ts`.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_killed_between_the_answer_and_the_save_leaves_a_sign_in_that_must_be_renewed() {
    let host = Host::new().await;
    host.write(SESSIONS, &expired_record());
    host.openai.openai().live = Some([].into());
    std::fs::create_dir(host.lock_path()).unwrap();
    let long_ago = SystemTime::now() - Duration::from_secs(121);
    set_lock_time(&host.lock_path(), long_ago).unwrap();
    host.register().await;

    let refused = access_of(&host.world.sign_ins).await;
    let error = &refused["cause"][0]["error"];
    assert_eq!(error["_tag"], "ProviderSetupError");
    assert_eq!(error["operation"], "refresh");
    assert!(!refused.to_string().contains("refresh_token_reused"));
    assert_eq!(host.read(SESSIONS), Value::Null);
    assert!(!host.lock_path().exists());
    // It is not tried again.
    let again = access_of(&host.world.sign_ins).await;
    assert_eq!(again["cause"][0]["error"]["operation"], "access");
    assert_eq!(host.openai.openai().refused, ["refresh-0"]);
    host.world.sign_ins.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn saves_a_token_it_was_renewing_when_node_left() {
    let host = Host::new().await;
    host.write(SESSIONS, &expired_record());
    let (_, node) = host.register().await;
    let pause = Pause::default();
    host.openai.openai().pause = Some(pause.clone());
    let sign_ins = host.world.sign_ins.clone();
    let asking = tokio::spawn(async move { access_of(&sign_ins).await });
    within(pause.entered.notified()).await;
    asking.abort();
    node.abort();
    until("the end", || !host.world.sign_ins.owns(INSTANCE)).await;

    let mut closing = host.world.sign_ins.close().boxed();
    assert!(futures::poll!(&mut closing).is_pending());
    pause.release.notify_one();
    within(closing).await;
    let saved = host.read(SESSIONS);
    assert_eq!(saved["sessions"][0]["refreshToken"], "refresh-1");
    assert!(!host.lock_path().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn gives_a_session_no_token_of_another_connection() {
    let host = Host::new().await;
    host.write(SESSIONS, &expired_record());
    host.register().await;
    let sign_ins = &host.world.sign_ins;
    let first = access_of(sign_ins).await["value"].take();
    let bound = |key: &Value| json!({ "registrationId": "one", "profileKey": key });
    let same = internal(sign_ins, ACCESS, &bound(&first["profileKey"])).await;
    assert_eq!(same["value"], first);
    let other = internal(sign_ins, ACCESS, &bound(&json!("0".repeat(64)))).await;
    assert_eq!(other["cause"][0]["error"]["operation"], "access");
    sign_ins.close().await;
}

/// Two that renew on their own would spend the same refresh token.
#[tokio::test(flavor = "multi_thread")]
async fn shares_one_connection_with_what_runs_codex_here() {
    let host = Host::new().await;
    host.write(SESSIONS, &expired_record());
    let sign_ins = &host.world.sign_ins;
    let owners = owners_among(sign_ins);
    assert!(owners(INSTANCE).is_none());
    let (_, node) = host.register().await;
    assert!(owners("another-instance").is_none());

    let saved = owners(INSTANCE).unwrap();
    let profile_key = saved.profile_key(&saved.read().await.ok().flatten().unwrap());
    let ask = |expected_profile_key: &str| {
        owned_chat_gpt_access(owners.clone())(CodexChatGptAuthInput {
            instance_id: INSTANCE.to_owned(),
            expected_profile_key: expected_profile_key.to_owned(),
        })
    };
    let (broker, link) =
        within(async { tokio::join!(ask(&profile_key), access_of(sign_ins)) }).await;
    assert_eq!(broker.as_deref(), Ok("access-1"));
    assert_eq!(link["value"]["accessToken"], "access-1");
    assert_eq!(host.openai.openai().refreshes, 1);
    assert_eq!(
        ask(&"0".repeat(64)).await.unwrap_err(),
        "The ChatGPT connection changed. Start a new session."
    );

    node.abort();
    until("the end", || !sign_ins.owns(INSTANCE)).await;
    assert!(owners(INSTANCE).is_none());
    assert_eq!(
        ask(&profile_key).await.unwrap_err(),
        "Nothing keeps this ChatGPT connection."
    );
    sign_ins.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_and_signs_out_a_connection_without_telling_node_a_token() {
    let mut source = Harness::make().await;
    source.signed_in().await;
    let profile = source.auth.export_profile().await.ok().unwrap();
    let secrets = [
        profile.credentials.access_token.clone(),
        profile.credentials.refresh_token.clone().unwrap(),
        profile.credentials.id_token.clone().unwrap(),
    ];
    let storage = Storage::new().await;
    let world = World::new("node");
    let client = source.services.client.clone();
    let (asks, _) = register_in(&world, storage.secrets.directory(), client).await;
    let read_profile = || {
        let payload = json!({ "registrationId": "one" });
        let sign_ins = world.sign_ins.clone();
        async move { internal(&sign_ins, PROFILE, &payload).await["value"].take() }
    };
    assert_eq!(read_profile().await, Value::Null);

    let payload = json!({ "instanceId": INSTANCE, "profile": profile });
    let imported = world.exit(IMPORT_PROFILE, &payload).await;
    assert_eq!(imported["_tag"], "Success", "{}", imported["cause"]);
    until("the gate to open", || !holds(&asks, "Begin")).await;
    let changed = ["Begin", "StopSessions", "Release Begin"];
    assert_eq!(session_asks(&asks), changed);
    let access = access_of(&world.sign_ins).await["value"].take();
    assert_eq!(access["accessToken"], secrets[0].as_str());
    let saved = read_profile().await;
    assert_eq!(
        saved,
        json!({
            "clientId": profile.credentials.client_id,
            "email": profile.credentials.email,
            "scopes": profile.credentials.scopes,
            "profileKey": access["profileKey"],
        })
    );

    let instance = json!({ "instanceId": INSTANCE });
    assert_eq!(
        world.exit(LOGOUT_ACP_REGISTRY, &instance).await,
        handed_back()
    );
    let signed_out = world.exit(LOGOUT, &instance).await;
    assert_eq!(signed_out["_tag"], "Success", "{}", signed_out["cause"]);
    until("the gate to open", || !holds(&asks, "Begin")).await;
    assert_eq!(session_asks(&asks), changed);
    assert_eq!(read_profile().await, Value::Null);

    let told = format!("{}{saved}{imported}{signed_out}", lock(&asks).sent);
    for secret in &secrets {
        assert!(!told.contains(secret.as_str()));
    }
    world.sign_ins.close().await;
}

/// An identity provider whose tokens cannot be read.
fn unreadable_tokens(client: ChatGptAuthClient) -> ChatGptAuthClient {
    let http = http_client(|request| async move {
        if request.url.ends_with("/discovery") {
            return json_response(
                200,
                &json!({
                    "issuer": ORIGIN,
                    "authorization_endpoint": format!("{ORIGIN}/authorize"),
                    "token_endpoint": format!("{ORIGIN}/token"),
                    "jwks_uri": format!("{ORIGIN}/jwks"),
                }),
            );
        }
        json_response(
            200,
            &json!({ "access_token": MARKER, "refresh_token": { "is": MARKER } }),
        )
    });
    ChatGptAuthClient { http, ..client }
}

#[tokio::test(flavor = "multi_thread")]
async fn quotes_no_token_that_it_cannot_read() {
    let host = Host::new().await;
    let client = unreadable_tokens(host.openai.services.client.clone());
    register_in(&host.world, host.directory(), client).await;
    let sign_ins = &host.world.sign_ins;
    let mut answers = Vec::new();

    // What Node sends.
    for tag in [
        REGISTER,
        PROFILE,
        ACCESS,
        "internal.providerAuth.start",
        "internal.providerAuth.answer",
    ] {
        let payload = json!({ "registrationId": { "is": MARKER }, "input": MARKER });
        let exit = internal(sign_ins, tag, &payload).await;
        assert_eq!(exit["_tag"], "Failure", "{tag}");
        answers.push(exit);
    }
    // What the identity provider answers.
    let mut record = expired_record();
    record["refreshToken"] = json!(MARKER);
    host.write(SESSIONS, &record);
    answers.push(access_of(sign_ins).await);
    // What is saved.
    record["accessToken"] = json!({ "is": MARKER });
    host.write(SESSIONS, &record);
    answers.push(access_of(sign_ins).await);
    answers.push(internal(sign_ins, PROFILE, &json!({ "registrationId": "one" })).await);

    for exit in answers {
        assert_eq!(exit["_tag"], "Failure");
        assert!(!exit.to_string().contains(MARKER));
    }
    host.world.sign_ins.close().await;
}
