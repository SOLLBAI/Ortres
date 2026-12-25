//! The handoff cases of `CodexChatGptAuth.test.ts`, then one for each way a handoff can end early.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt as _;
use pretty_assertions::{assert_eq, assert_ne};
use reqwest::Url;
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpStream;

use super::*;
use crate::provider::codex_chat_gpt_auth::CodexChatGptCredentials;
use crate::provider::codex_chat_gpt_auth::address::test_harness::{
    Form, Harness, INSTANCE, ORIGIN, Storage, fetch, param, within,
};
use crate::provider::provider_credential_store;

type HandoffResult = Result<ChatGptHandoffState, ProviderSetupError>;

/// Signs in on the machine of `h` for `destination`.
fn handoff(
    h: &Harness,
    destination: &Storage,
    profile: Option<ChatGptReconnectProfile>,
) -> BoxStream<'static, HandoffResult> {
    subscribe_chat_gpt_handoff(
        ChatGptHandoffInput {
            instance_id: INSTANCE.to_owned(),
            environment_id: destination.environment.get_environment_id().to_owned(),
            attempt_id: "test-handoff".to_owned(),
            return_url: h.return_url.clone(),
            profile,
        },
        "owner".to_owned(),
        Some(ChatGptHandoffEndpoints {
            discovery_url: format!("{ORIGIN}/discovery"),
            resource: format!("{ORIGIN}/v1"),
        }),
        h.services.client.clone(),
        h.services.environment.clone(),
    )
    .boxed()
}

/// Reads up to the state that waits for the browser.
async fn waiting(states: &mut BoxStream<'static, HandoffResult>) -> ProviderAuthState {
    let found = async {
        loop {
            match states.next().await.expect("the handoff goes on") {
                Ok(ChatGptHandoffState::Auth { state }) if state.phase == "waiting" => {
                    return state;
                }
                Ok(_) => {}
                Err(error) => panic!("{error}"),
            }
        }
    };
    within(found).await
}

fn finished(state: Option<HandoffResult>) -> ChatGptTransferredProfile {
    match state {
        Some(Ok(ChatGptHandoffState::Finished { profile })) => profile,
        _ => panic!("the handoff did not finish"),
    }
}

#[tokio::test]
async fn primary_completes_oauth_and_destination_imports_and_owns_the_refresh_session() {
    let mut h = Harness::make().await;
    let (destination, storage) = h.destination().await;
    let before = h.storage.len();
    let mut states = handoff(&h, &storage, None);
    let callback = h.prepare_callback(&waiting(&mut states).await);
    let browser = tokio::spawn(async move { fetch(&callback).await.map(|page| page.status) });
    let states = within(states.collect::<Vec<_>>()).await;
    assert_eq!(within(browser).await.unwrap().unwrap(), 200);
    let profile = finished(states.into_iter().next_back());
    assert_eq!(h.storage.len(), before);
    assert!(h.read().is_none());

    let stopped = Arc::new(AtomicBool::new(false));
    let stopping = Arc::clone(&stopped);
    let stop_sessions = async move {
        stopping.store(true, Ordering::SeqCst);
        Ok(())
    };
    let imported = destination
        .import_profile(profile.clone(), stop_sessions.boxed())
        .await
        .unwrap();
    assert!(stopped.load(Ordering::SeqCst));
    assert_eq!(imported.phase, "succeeded");
    let saved = destination.read().await.unwrap().unwrap();
    assert_eq!(saved.client_id, profile.registration.client_id);
    assert_eq!(saved.refresh_token.as_deref(), Some("initial-refresh"));
    let reconnect = destination
        .reconnect_profile("chatgpt")
        .await
        .unwrap()
        .unwrap();
    assert!(reconnect.id_token_hint == profile.credentials.id_token);
    let reconnect = serde_json::to_value(reconnect).unwrap();
    assert!(reconnect.get("refreshToken").is_none());

    let expired = CodexChatGptCredentials {
        expires_at: 0.0,
        ..saved
    };
    provider_credential_store::make(&storage.secrets, "codex-chatgpt", INSTANCE)
        .set(&serde_json::to_vec(&expired).unwrap())
        .unwrap();
    destination.access().await.ok().unwrap();
    let openai = h.openai();
    let exchanges = |grant_type: &str| {
        let of_type = |form: &&Form| form.get("grant_type") == Some(grant_type);
        openai.exchanges.iter().filter(of_type).count()
    };
    assert_eq!(exchanges("authorization_code"), 1);
    assert_eq!(exchanges("refresh_token"), 1);
}

#[tokio::test]
async fn primary_handoff_reuses_the_selected_registration_and_id_token_hint() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    let profile = h.auth.reconnect_profile("chatgpt").await.unwrap().unwrap();
    let destination = Storage::new().await;
    let mut states = handoff(&h, &destination, Some(profile.clone()));
    let state = waiting(&mut states).await;
    let url = Url::parse(state.authorization_url.as_deref().unwrap()).unwrap();
    assert_eq!(param(&url, "client_id").unwrap(), profile.client_id);
    assert!(profile.id_token_hint.is_some());
    assert!(param(&url, "id_token_hint") == profile.id_token_hint);
    assert_eq!(param(&url, "login_hint"), profile.email.flatten());
    assert_eq!(
        param(&url, "ext_agent_host_id").unwrap(),
        format!("urn:uuid:{}", destination.environment.get_environment_id())
    );
    let callback = h.prepare_callback(&state);
    let browser = tokio::spawn(async move { fetch(&callback).await.is_ok() });
    let states = within(states.collect::<Vec<_>>()).await;
    finished(states.into_iter().next_back());
    assert!(within(browser).await.unwrap());
}

#[tokio::test]
async fn cancelling_primary_handoff_closes_its_callback_listener_without_saving_credentials() {
    let mut h = Harness::make().await;
    let mut states = handoff(&h, &h.storage, None);
    let callback = h.prepare_callback(&waiting(&mut states).await);
    let address = ("127.0.0.1", callback.port().unwrap());
    let mut open = TcpStream::connect(address).await.unwrap();
    drop(states);
    // The listener goes before the connections it accepted, so an end here means it is gone.
    let mut rest = Vec::new();
    let _ = within(open.read_to_end(&mut rest)).await;
    assert!(rest.is_empty());
    assert!(fetch(&callback).await.is_err());
    assert!(h.read().is_none());
}

#[tokio::test]
async fn a_failed_handoff_ends_with_the_failed_sign_in() {
    let mut h = Harness::make().await;
    h.openai().invalid_nonce = true;
    let mut states = handoff(&h, &h.storage, None);
    let callback = h.prepare_callback(&waiting(&mut states).await);
    let browser = tokio::spawn(async move { fetch(&callback).await.is_ok() });
    let states = within(states.collect::<Vec<_>>()).await;
    match states.last() {
        Some(Ok(ChatGptHandoffState::Auth { state })) => assert_eq!(state.phase, "failed"),
        _ => panic!("the handoff did not fail"),
    }
    assert!(within(browser).await.unwrap());
}

#[tokio::test]
async fn two_handoffs_for_one_instance_do_not_wait_for_each_other() {
    let mut h = Harness::make().await;
    let mut first = handoff(&h, &h.storage, None);
    let mut second = handoff(&h, &h.storage, None);
    let first = h.prepare_callback(&waiting(&mut first).await);
    let second = h.prepare_callback(&waiting(&mut second).await);
    assert_ne!(first.port(), second.port());
}
