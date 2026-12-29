//! Against what Node asked the relay, answered and stored
//! (rust/fixtures/golden/connect/relay.json), and what a crash in between leaves.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Mutex;

use futures::{StreamExt as _, stream};
use pretty_assertions::assert_eq;
use ring::signature::{ED25519, UnparsedPublicKey};

use super::*;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::auth_utils::base64_url_decode;
use crate::cloud::cli_credential::CLOUD_CLI_OAUTH_TOKEN_SECRET;
use crate::cloud::config::CLOUD_ENDPOINT_RUNTIME_CONFIG;
use crate::cloud::connect_credentials::tests::stored_pair;
use crate::cloud::environment_keys;
use crate::cloud::link_state::CLOUD_CLI_DESIRED_LINK_SECRET;
use crate::cloud::public_config::CliOAuth;
use crate::forge::source_control_github::server_git_hub_rest::{HttpRequest, HttpResponse};

fn golden() -> Value {
    serde_json::from_str(include_str!(
        "../../../../fixtures/golden/connect/relay.json"
    ))
    .unwrap()
}

/// Everything outside of the link: a relay with its answers ready, and a tunnel.
#[derive(Default)]
struct World {
    replies: Mutex<VecDeque<Value>>,
    asked: Mutex<Vec<HttpRequest>>,
    tunnels: Mutex<Vec<Option<RelayManagedEndpointRuntimeConfig>>>,
    recoveries: Mutex<Vec<RelayManagedEndpointRuntimeConfig>>,
    failure: Mutex<Option<String>>,
    catch_ups: Mutex<usize>,
}

impl Tunnel for Arc<World> {
    fn apply(
        &self,
        config: Option<RelayManagedEndpointRuntimeConfig>,
    ) -> BoxFuture<'static, CloudManagedEndpointRuntimeStatus> {
        self.tunnels.lock().unwrap().push(config.clone());
        let status = match (config, self.failure.lock().unwrap().clone()) {
            (None, _) => CloudManagedEndpointRuntimeStatus::Disabled,
            (Some(config), None) => CloudManagedEndpointRuntimeStatus::Running {
                provider_kind: config.provider_kind,
                pid: 4242,
                tunnel_id: config.tunnel_id,
                tunnel_name: config.tunnel_name,
            },
            (Some(config), Some(reason)) => CloudManagedEndpointRuntimeStatus::Failed {
                provider_kind: config.provider_kind,
                failure: "spawn-failed",
                reason,
                tunnel_id: config.tunnel_id,
                tunnel_name: config.tunnel_name,
            },
        };
        std::future::ready(status).boxed()
    }

    fn request_recovery(&self, config: RelayManagedEndpointRuntimeConfig) {
        self.recoveries.lock().unwrap().push(config);
    }

    fn hostname(&self) -> BoxFuture<'static, Option<String>> {
        std::future::ready(None).boxed()
    }

    fn ingress_origin(&self) -> BoxFuture<'static, Option<String>> {
        std::future::ready(None).boxed()
    }
}

struct Rig {
    link: Arc<CloudLink>,
    world: Arc<World>,
    secrets: Arc<ServerSecretStore>,
    environment_key: Vec<u8>,
}

fn rig(golden: &Value, secrets: &Value) -> Rig {
    let store = Arc::new(ServerSecretStore::in_memory());
    let byte = u8::try_from(golden["environmentKeyByte"].as_u64().unwrap()).unwrap();
    let (pair, environment_key) = stored_pair(byte);
    store.set("cloud-link-ed25519-key-pair", &pair).unwrap();
    for (name, value) in secrets.as_object().unwrap() {
        store.set(name, value.as_str().unwrap().as_bytes()).unwrap();
    }
    let now_ms = golden["now"].as_i64().unwrap();
    // Node's recording has a credential that never ends.
    if store.get(CLOUD_CLI_OAUTH_TOKEN_SECRET).unwrap().is_some() {
        let token = json!({
            "accessToken": "test-cli-token",
            "refreshToken": "test-refresh",
            "expiresAtEpochMs": now_ms * 2,
        });
        store
            .set(CLOUD_CLI_OAUTH_TOKEN_SECRET, token.to_string().as_bytes())
            .unwrap();
    }
    let world = Arc::new(World::default());
    let relay = Arc::clone(&world);
    let http: HttpClient = Arc::new(move |request| {
        relay.asked.lock().unwrap().push(request);
        let reply = relay.replies.lock().unwrap().pop_front();
        async move {
            let reply = reply.ok_or("ENOTFOUND")?;
            let body = match &reply["body"] {
                Value::String(text) => text.clone(),
                body => body.to_string(),
            };
            let headers = reply["headers"].as_object().into_iter().flatten();
            Ok(HttpResponse {
                status: u16::try_from(reply["status"].as_u64().unwrap()).unwrap(),
                headers: headers
                    .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned()))
                    .collect::<HashMap<_, _>>(),
                body: stream::iter([Ok(body.into_bytes())]).boxed(),
            })
        }
        .boxed()
    });
    let now: Now = Arc::new(move || now_ms);
    let cli = CliCredential::new(
        Arc::clone(&store),
        None::<CliOAuth>,
        Arc::clone(&http),
        Arc::clone(&now),
    );
    let descriptor = golden["descriptor"].clone();
    let own_origin = golden["ownOrigin"].as_str().map(str::to_owned);
    let caught_up = Arc::clone(&world);
    let link = CloudLink::new(CloudLinkDeps {
        state: LinkState::new(Arc::clone(&store)),
        tunnel: Arc::new(Arc::clone(&world)),
        signing_key: Arc::new(environment_keys::layer(store.as_ref()).unwrap()),
        environment_id: golden["environmentId"].as_str().unwrap().to_owned(),
        descriptor: Arc::new(move || std::future::ready(Some(descriptor.clone())).boxed()),
        http: Arc::clone(&http),
        direct_http: http,
        relay_url: golden["relayUrl"].as_str().map(str::to_owned),
        cli: Arc::new(cli),
        own_origin: Arc::new(move || own_origin.clone()),
        now,
        request_catch_up: Arc::new(move || *caught_up.catch_ups.lock().unwrap() += 1),
    });
    Rig {
        link,
        world,
        secrets: store,
        environment_key,
    }
}

/// `{ header, payload }` of a proof that this environment signed.
fn opened(proof: &str, environment_key: &[u8]) -> Value {
    let (input, signature) = proof.rsplit_once('.').unwrap();
    UnparsedPublicKey::new(&ED25519, environment_key)
        .verify(input.as_bytes(), &base64_url_decode(signature).unwrap())
        .unwrap();
    let (header, payload) = input.split_once('.').unwrap();
    let read = |part: &str| -> Value {
        serde_json::from_slice(&base64_url_decode(part).unwrap()).unwrap()
    };
    let mut payload = read(payload);
    assert!(payload["jti"].as_str().unwrap().len() >= 32);
    payload["jti"] = json!("{{jti}}");
    json!({ "header": read(header), "payload": payload })
}

/// A request as the recording has it.
fn asked(request: &HttpRequest, environment_key: &[u8]) -> Value {
    let header = |wanted: &str| {
        let found = request.headers.iter().find(|(name, _)| name == wanted);
        found.map(|(_, value)| value.clone())
    };
    let mut body: Value = request
        .body
        .as_ref()
        .map_or(Value::Null, |body| serde_json::from_slice(body).unwrap());
    let mut proof = Value::Null;
    if let Some(token) = body.get("proof").and_then(Value::as_str) {
        proof = json!(opened(token, environment_key).to_string());
        body["proof"] = json!("{{proof}}");
    }
    json!({
        "method": request.method.as_str(),
        "url": request.url,
        "authorization": header("authorization"),
        "contentType": header("content-type"),
        "body": if body.is_null() { Value::Null } else { json!(body.to_string()) },
        "proof": proof,
    })
}

fn registered(registration: Registration) -> Value {
    match registration {
        Registration::NotLinked => json!({ "status": "not_linked" }),
        Registration::Superseded => json!({ "status": "superseded" }),
        Registration::Revoked => json!({ "status": "revoked" }),
        Registration::RecoveryRequired(config) => {
            json!({ "status": "recovery_required", "config": config })
        }
        Registration::Ready(status) => {
            json!({ "status": "ready", "endpointRuntimeStatus": status })
        }
    }
}

async fn answer(rig: &Rig, call: &str, input: &Value) -> Result<Value, LinkError> {
    let link = &rig.link;
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    Ok(match call {
        "linkProof" => {
            let request = LinkProofRequest::decode(input.as_object().unwrap()).unwrap();
            let proof = link.link_proof(request).await?;
            opened(proof.as_str().unwrap(), &rig.environment_key)
        }
        "relayConfig" => {
            let config = RelayConfig::decode(input.as_object().unwrap()).unwrap();
            link.apply_relay_config(config).await?
        }
        "unlink" => link.unlink().await?,
        "preferences" => {
            let preferences = Preferences {
                publish_agent_activity: input["publishAgentActivity"].as_bool().unwrap(),
                hold_webhooks_while_offline: input["holdWebhooksWhileOffline"].as_bool(),
            };
            link.update_preferences(preferences, None).await?
        }
        "liveActivity" => link.update_live_activity(input.as_bool().unwrap()).await?,
        "reconcile" => match link.reconcile_desired(&text(input)).await? {
            None => Value::Null,
            Some(DesiredLink::Managed) => json!("managed"),
            Some(DesiredLink::PublishOnly) => json!("publish_only"),
        },
        "register" => registered(link.register(&text(input), false).await?),
        "recover" => {
            let expected = serde_json::from_value(input["expected"].clone()).ok();
            let recovered = link.recover(&text(&input["origin"]), expected.as_ref(), false);
            json!(recovered.await?)
        }
        "startStored" => {
            let needs_confirmed = input["needsConfirmedOrigin"].as_bool().unwrap();
            let started = link.start_stored_tunnel(&text(&input["origin"]), needs_confirmed);
            json!(started.await?)
        }
        "release" => json!(link.release_on_shutdown(|| false).await?),
        other => panic!("{other}"),
    })
}

fn stored(secrets: &ServerSecretStore, names: &Value) -> BTreeMap<String, String> {
    let known = [
        "cloud-cli-desired-link",
        "cloud-endpoint-confirmed-origin",
        "cloud-endpoint-runtime-config",
        "cloud-hold-webhooks-while-offline",
        "cloud-link-revoked",
        "cloud-linked-user-id",
        "cloud-mint-ed25519-public-key",
        "cloud-publish-agent-activity",
        "cloud-relay-environment-credential",
        "cloud-relay-issuer",
        "cloud-relay-url",
    ];
    let expected = names.as_object().unwrap().keys().map(String::as_str);
    let names = known.into_iter().chain(expected);
    names
        .filter(|name| *name != CLOUD_CLI_OAUTH_TOKEN_SECRET)
        .filter_map(|name| {
            let value = secrets.get(name).unwrap()?;
            Some((name.to_owned(), String::from_utf8(value).unwrap()))
        })
        .collect()
}

#[tokio::test]
async fn asks_the_relay_and_stores_the_link_as_node_does() {
    let golden = golden();
    let mut done = 0;
    for case in golden["cases"].as_array().unwrap() {
        // This store cannot fail to write; `link_state` tests what half a change leaves.
        if case.get("unwritable").is_some() {
            continue;
        }
        let name = case["name"].as_str().unwrap();
        let rig = rig(&golden, &case["secrets"]);
        *rig.world.replies.lock().unwrap() = case["replies"]
            .as_array()
            .unwrap()
            .iter()
            .cloned()
            .collect();
        *rig.world.failure.lock().unwrap() = case["runtimeFailure"].as_str().map(str::to_owned);

        let outcome = answer(&rig, case["call"].as_str().unwrap(), &case["input"]).await;
        let expected = &case["answer"];
        match outcome {
            Ok(value) => assert_eq!(value, expected["ok"], "{name}"),
            Err(error) => {
                let expected = &expected["error"];
                assert_eq!(error.message(), expected["message"], "{name}");
                let runtime_status = error.refusal.endpoint_runtime_status();
                assert_eq!(
                    runtime_status.unwrap_or(&Value::Null),
                    &expected["runtimeStatus"],
                    "{name}"
                );
                let is_retryable = error.retry != Retry::Never;
                // A route has no use for it, so its refusal keeps less.
                if !matches!(case["call"].as_str(), Some("relayConfig")) {
                    assert_eq!(is_retryable, expected["isRetryable"], "{name}");
                    let wait = match error.retry {
                        Retry::Relay(wait) => wait,
                        _ => None,
                    };
                    assert_eq!(wait, expected["retryAfterMillis"].as_u64(), "{name}");
                }
            }
        }
        let requests = rig.world.asked.lock().unwrap();
        let requests: Vec<_> = requests
            .iter()
            .map(|request| asked(request, &rig.environment_key))
            .collect();
        assert_eq!(json!(requests), case["asked"], "{name}");
        assert!(rig.world.replies.lock().unwrap().is_empty(), "{name}");
        assert_eq!(
            json!(*rig.world.tunnels.lock().unwrap()),
            case["tunnels"],
            "{name}"
        );
        assert_eq!(
            json!(*rig.world.recoveries.lock().unwrap()),
            case["recoveries"],
            "{name}"
        );
        assert_eq!(
            json!(*rig.world.catch_ups.lock().unwrap()),
            case["catchUps"],
            "{name}"
        );
        let mut expected: BTreeMap<String, String> =
            serde_json::from_value(case["stored"].clone()).unwrap();
        expected.remove(CLOUD_CLI_OAUTH_TOKEN_SECRET);
        assert_eq!(stored(&rig.secrets, &case["stored"]), expected, "{name}");
        done += 1;
    }
    assert_eq!(done, 76);
}

fn case<'a>(golden: &'a Value, name: &str) -> &'a Value {
    let mut cases = golden["cases"].as_array().unwrap().iter();
    cases.find(|case| case["name"] == name).unwrap()
}

/// A restart after each write of a new link: the stored tunnel starts only when it is whole, and
/// linking again always ends in the new link.
#[tokio::test]
async fn a_restart_in_the_middle_of_a_link_runs_one_tunnel_at_most() {
    let golden = golden();
    let relink = case(&golden, "link.over-another-tunnel");
    let origin = golden["ownOrigin"].as_str().unwrap();
    let (before, after) = (&relink["secrets"], &relink["stored"]);
    // The order of `store_writes`, and then of the confirmed origin.
    let order = [
        (CLOUD_ENDPOINT_CONFIRMED_ORIGIN, false),
        (CLOUD_ENDPOINT_RUNTIME_CONFIG, false),
        ("cloud-relay-url", true),
        ("cloud-relay-issuer", true),
        ("cloud-linked-user-id", true),
        ("cloud-relay-environment-credential", true),
        ("cloud-mint-ed25519-public-key", true),
        (CLOUD_ENDPOINT_RUNTIME_CONFIG, true),
        (CLOUD_ENDPOINT_CONFIRMED_ORIGIN, true),
    ];
    for done in 0..=order.len() {
        let mut held = before.clone();
        for (name, is_kept) in &order[..done] {
            if *is_kept {
                held[*name] = after[*name].clone();
            } else {
                held.as_object_mut().unwrap().remove(*name);
            }
        }
        let rig = rig(&golden, &held);
        let started = rig.link.start_stored_tunnel(origin, true).await;
        let is_whole = done == 0 || done == order.len();
        assert_eq!(started.ok(), Some(is_whole), "{done}");
        let running: Vec<_> = rig.world.tunnels.lock().unwrap().drain(..).collect();
        assert_eq!(running.len(), usize::from(is_whole), "{done}");

        *rig.world.replies.lock().unwrap() = relink["replies"]
            .as_array()
            .unwrap()
            .iter()
            .cloned()
            .collect();
        let config = RelayConfig::decode(relink["input"].as_object().unwrap()).unwrap();
        assert!(rig.link.apply_relay_config(config).await.is_ok(), "{done}");
        // The old tunnel is stopped before the new one runs.
        let tunnels = rig.world.tunnels.lock().unwrap();
        assert_eq!(json!(*tunnels), relink["tunnels"], "{done}");
        let expected: BTreeMap<String, String> = serde_json::from_value(after.clone()).unwrap();
        assert_eq!(stored(&rig.secrets, after), expected, "{done}");
    }
}

/// The relay replaced the tunnel, and the crash came before all of it was stored.
#[tokio::test]
async fn a_restart_in_the_middle_of_a_recovery_waits_for_the_relay() {
    let golden = golden();
    let recover = case(&golden, "recover");
    let origin = golden["ownOrigin"].as_str().unwrap();
    let mut held = recover["secrets"].clone();
    held[CLOUD_ENDPOINT_RUNTIME_CONFIG] = recover["stored"][CLOUD_ENDPOINT_RUNTIME_CONFIG].clone();
    for is_origin_left in [true, false] {
        if !is_origin_left {
            held.as_object_mut()
                .unwrap()
                .remove(CLOUD_ENDPOINT_CONFIRMED_ORIGIN);
        }
        let rig = rig(&golden, &held);
        // The origin was confirmed for the tunnel that is gone.
        let started = rig.link.start_stored_tunnel(origin, true).await;
        assert_eq!(started.ok(), Some(false));
        let ready = json!({ "status": 200, "body": { "status": "ready" } });
        rig.world.replies.lock().unwrap().push_back(ready);
        let registration = rig.link.register(origin, false).await;
        assert!(matches!(registration, Ok(Registration::Ready(_))));
        assert_eq!(rig.world.tunnels.lock().unwrap().len(), 1);
    }
}

/// The relay made the link, and the crash came before anything of it was stored.
#[tokio::test]
async fn a_restart_in_the_middle_of_a_wanted_link_links_again() {
    let golden = golden();
    let reconcile = case(&golden, "reconcile");
    let rig = rig(&golden, &reconcile["secrets"]);
    let origin = golden["ownOrigin"].as_str().unwrap();
    for _ in 0..2 {
        *rig.world.replies.lock().unwrap() = reconcile["replies"]
            .as_array()
            .unwrap()
            .iter()
            .cloned()
            .collect();
        let mode = rig.link.reconcile_desired(origin).await;
        assert_eq!(mode.ok(), Some(Some(DesiredLink::Managed)));
    }
    let tunnels = rig.world.tunnels.lock().unwrap();
    let running: Vec<_> = tunnels.iter().map(Option::is_some).collect();
    assert_eq!(running, [false, true, false, true]);
}

#[tokio::test]
async fn a_client_that_goes_away_does_not_stop_a_change() {
    let golden = golden();
    let unlink = case(&golden, "unlink");
    let rig = rig(&golden, &unlink["secrets"]);
    let mut asked = Box::pin(rig.link.unlink());
    assert!(futures::poll!(asked.as_mut()).is_pending());
    drop(asked);
    // The next change waits for its turn, which comes when the first one is through.
    assert!(rig.link.unlink().await.is_ok());
    let left = stored(&rig.secrets, &unlink["secrets"]);
    assert!(left.is_empty(), "{:?}", left.keys());
    assert_eq!(rig.world.tunnels.lock().unwrap().len(), 2);
    assert_eq!(
        rig.secrets.get(CLOUD_CLI_DESIRED_LINK_SECRET).unwrap(),
        None
    );
}
