//! `CodexChatGptAuth.test.ts`, without its handoff cases, then what those cases leave open.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt as _;
use ortres_orchestration::provider_session_manager::{
    ProviderSessionManagerV2Result, ReleaseProviderSessionInput,
};
use ortres_provider::provider_core::server_provider_auth_flow::ProviderAuthStartOptions;
use ortres_store::recovery_thread_ids::RecoveryKind;
use pretty_assertions::{assert_eq, assert_ne};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::{Notify, broadcast};

use super::super::{as_object, decode_credentials_object};
use super::test_harness::*;
use super::*;
use crate::provider::codex_managed_token_broker::CodexManagedTokenBroker;
use crate::provider::codex_managed_token_broker::tests::{ask, connect};
use crate::provider::provider_auth_service::{
    ProviderAuthController, ProviderAuthInstance, ProviderAuthInstances, ProviderAuthProjections,
    ProviderAuthService, ProviderAuthSessions, ProviderAuthStartInput, make_provider_auth_service,
};
use crate::provider::provider_credential_store;

const OTHER_ACCOUNT: &str = "oaiapp_other_account";

fn message(state: &ProviderAuthState) -> &str {
    state.message.as_deref().unwrap()
}

fn methods(state: &ProviderAuthState) -> &[ProviderAuthMethod] {
    state.methods.as_deref().unwrap()
}

fn profile_ids(state: &ProviderAuthState) -> Vec<&str> {
    let ids = methods(state).iter().map(|method| method.id.as_str());
    ids.filter(|id| id.starts_with("chatgpt-profile:"))
        .collect()
}

fn find_method<'a>(state: &'a ProviderAuthState, id: &str) -> &'a ProviderAuthMethod {
    methods(state)
        .iter()
        .find(|method| method.id == id)
        .unwrap()
}

fn decode_record(record: &Value) -> Option<CodexChatGptCredentials> {
    decode_credentials_object(as_object(record).ok()?).ok()
}

fn unwrap_err<T>(result: SetupResult<T>) -> ProviderSetupError {
    result.err().expect("the call fails")
}

fn port(url: &str) -> u16 {
    Url::parse(url).unwrap().port().unwrap()
}

fn sorted_keys(url: &Url) -> Vec<String> {
    let mut keys: Vec<String> = url.query_pairs().map(|(key, _)| key.into_owned()).collect();
    keys.sort();
    keys
}

fn is_random_token(value: &str) -> bool {
    let is_allowed = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_';
    value.len() == 43 && value.bytes().all(is_allowed)
}

#[tokio::test]
async fn changing_account_registers_a_new_user_owned_client_and_then_reuses_that_registration() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    h.set_callback_client_id(OTHER_ACCOUNT);
    h.set_identity("other-user", "other@example.test");
    h.change_account().await;
    h.phase("succeeded").await;
    assert_eq!(
        h.authorized(1, "client_id").unwrap(),
        "dynamic_agent_client"
    );
    assert_eq!(h.exchanged(1, "client_id").unwrap(), OTHER_ACCOUNT);
    let saved = h.read().unwrap();
    assert_eq!(saved.client_id, OTHER_ACCOUNT);
    assert_eq!(saved.subject, "other-user");
    assert_eq!(saved.email.as_deref(), Some("other@example.test"));
    let redirect_uri = h.authorized(1, "redirect_uri").unwrap();
    h.signed_in().await;
    assert_eq!(h.authorized(2, "client_id").unwrap(), OTHER_ACCOUNT);
    assert_same_callback(&h.authorized(2, "redirect_uri").unwrap(), &redirect_uri);
}

#[tokio::test]
async fn failed_account_change_preserves_the_original_credentials_and_registration() {
    for failure in ["identity", "sharing"] {
        let mut h = Harness::make().await;
        h.signed_in().await;
        let before = h.stored_records();
        h.set_callback_client_id(OTHER_ACCOUNT);
        if failure == "identity" {
            h.openai().invalid_nonce = true;
        } else {
            h.decline_sharing();
        }
        h.change_account().await;
        h.phase("failed").await;
        assert_eq!(
            h.authorized(1, "client_id").unwrap(),
            "dynamic_agent_client"
        );
        if failure == "sharing" {
            let original = before
                .iter()
                .find(|record| record.get("accessToken").is_some());
            assert!(h.read() == decode_record(original.unwrap()));
            assert_eq!(h.stored_profiles().len(), 2);
        } else {
            assert_eq!(h.stored_records(), before);
        }
    }
}

#[tokio::test]
async fn reauthorizes_on_an_available_port_when_the_original_callback_port_is_occupied() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    let original = port(&h.authorized(0, "redirect_uri").unwrap());
    let _occupied = tokio::net::TcpListener::bind(("127.0.0.1", original))
        .await
        .unwrap();
    h.signed_in().await;
    assert_ne!(port(&h.authorized(1, "redirect_uri").unwrap()), original);
    assert_eq!(h.authorized(1, "client_id").unwrap(), "oaiapp_test");
    assert_eq!(h.openai().exchanges.len(), 2);
}

#[tokio::test]
async fn reauthorizes_a_registration_without_persisting_its_original_port() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    h.auth.revoke().await.unwrap();
    h.storage.rewrite(|record| {
        record.get("profiles")?;
        Some(json!({ "clientId": "oaiapp_test" }))
    });
    h.signed_in().await;
    assert_eq!(h.authorized(1, "client_id").unwrap(), "oaiapp_test");
    let redirect_uri = Url::parse(&h.exchanged(1, "redirect_uri").unwrap()).unwrap();
    assert_eq!(redirect_uri.host_str(), Some("127.0.0.1"));
}

#[tokio::test]
async fn separate_codex_accounts_register_independently_and_disconnect_only_their_own_tokens() {
    let storage = Storage::new().await;
    let mut personal = Harness::make_for("codex_personal", &storage).await;
    let mut work = Harness::make_for("codex_work", &storage).await;
    personal.signed_in().await;
    let personal_credentials = personal.read().unwrap();
    assert!(work.read().is_none());
    work.signed_in().await;
    assert_eq!(
        work.authorized(0, "client_id").unwrap(),
        "dynamic_agent_client"
    );
    assert_ne!(
        personal.auth.controller.credential_binding().key,
        work.auth.controller.credential_binding().key
    );
    work.log_out().await;
    assert!(work.read().is_none());
    assert!(personal.read().unwrap() == personal_credentials);
}

#[tokio::test]
async fn emits_the_guides_first_time_authorization_request_and_fresh_reauthorization_values() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    let destination = r#"content="1;url=http://localhost:7001/welcome""#;
    assert!(h.callback_responses[0].body.contains(destination));
    let first = h.authorization_requests[0].clone();
    let host_id = format!("urn:uuid:{}", h.storage.environment.get_environment_id());
    assert_eq!(param(&first, "ext_agent_host_id").unwrap(), host_id);
    assert_eq!(first.origin().ascii_serialization(), ORIGIN);
    assert_eq!(first.path(), "/authorize");
    assert_eq!(
        sorted_keys(&first),
        [
            "agent_name_hint",
            "client_id",
            "code_challenge",
            "code_challenge_method",
            "ext_agent_host_id",
            "nonce",
            "redirect_uri",
            "resource",
            "response_type",
            "scope",
            "state",
        ]
    );
    for (name, expected) in [
        ("client_id", "dynamic_agent_client"),
        ("agent_name_hint", "Ortres"),
        ("response_type", "code"),
        (
            "scope",
            "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
        ),
        ("resource", "https://identity.test/v1"),
        ("code_challenge_method", "S256"),
    ] {
        assert_eq!(param(&first, name).unwrap(), expected);
    }
    let callback = Url::parse(&param(&first, "redirect_uri").unwrap()).unwrap();
    assert_eq!(callback.scheme(), "http");
    assert_eq!(callback.host_str(), Some("127.0.0.1"));
    assert_eq!(callback.path(), "/auth/callback");
    assert!(callback.port().unwrap() > 0);
    for key in ["state", "nonce", "code_challenge"] {
        assert!(is_random_token(&param(&first, key).unwrap()), "{key}");
    }
    assert_ne!(param(&first, "state"), param(&first, "nonce"));

    let original_id_token = h.read().unwrap().id_token.unwrap();
    h.signed_in().await;
    let second = h.authorization_requests[1].clone();
    assert_eq!(param(&second, "client_id").unwrap(), "oaiapp_test");
    assert_eq!(param(&second, "login_hint").unwrap(), "hidden@example.test");
    assert!(param(&second, "id_token_hint").unwrap() == original_id_token);
    assert_eq!(param(&second, "ext_agent_host_id").unwrap(), host_id);
    assert_same_callback(
        &param(&second, "redirect_uri").unwrap(),
        &param(&first, "redirect_uri").unwrap(),
    );
    let mut expected = sorted_keys(&first);
    expected.retain(|key| key != "agent_name_hint");
    expected.extend(["login_hint".to_owned(), "id_token_hint".to_owned()]);
    expected.sort();
    assert_eq!(sorted_keys(&second), expected);
    for key in ["state", "nonce", "code_challenge"] {
        assert_ne!(param(&first, key), param(&second, key), "{key}");
    }

    h.log_out().await;
    h.signed_in().await;
    let reconnect = h.authorization_requests[2].clone();
    assert_eq!(param(&reconnect, "client_id").unwrap(), "oaiapp_test");
    assert_same_callback(
        &param(&reconnect, "redirect_uri").unwrap(),
        &param(&first, "redirect_uri").unwrap(),
    );
    assert_eq!(param(&reconnect, "agent_name_hint"), None);
    assert!(param(&reconnect, "id_token_hint").is_none());
    assert_eq!(
        param(&reconnect, "login_hint").unwrap(),
        "hidden@example.test"
    );
    assert_eq!(param(&reconnect, "ext_agent_host_id").unwrap(), host_id);
    assert_eq!(
        h.exchanged(2, "redirect_uri"),
        param(&reconnect, "redirect_uri")
    );
    assert_eq!(h.openai().jwks_requests, 1);

    h.openai().signing_key = SigningKey::new("rotated", 2);
    h.log_out().await;
    h.signed_in().await;
    assert_eq!(h.openai().jwks_requests, 2);
    h.clock.adjust(10 * 60 * 1_000);
    h.log_out().await;
    h.signed_in().await;
    assert_eq!(h.openai().jwks_requests, 3);
}

#[tokio::test]
async fn returns_to_the_initiating_client_only_after_sign_in_has_verified_and_saved_credentials() {
    let mut h = Harness::make().await;
    h.return_url =
        "http://localhost:7001/settings/providers?instanceId=codex_work&code=secret-code"
            .to_owned();
    h.sign_in().await;
    assert!(h.read().is_some());
    let response = &h.callback_responses[0];
    assert!(response.header("content-type").contains("text/html"));
    assert_eq!(response.header("cache-control"), "no-store");
    assert_eq!(response.header("referrer-policy"), "no-referrer");
    let policy = response.header("content-security-policy");
    assert!(policy.contains("default-src 'none'"));
    for expected in [
        "You&#39;re signed in",
        r#"content="1;url=http://localhost:7001/settings/providers?instanceId=codex_work""#,
        r#"history.replaceState(null,"","/auth/callback")"#,
    ] {
        assert!(response.body.contains(expected), "{expected}");
    }
    for secret in [
        "secret-code",
        "authorization-code",
        "initial-access",
        "hidden@example.test",
    ] {
        assert!(!response.body.contains(secret), "{secret}");
    }
}

#[tokio::test]
async fn does_not_redirect_to_an_arbitrary_return_url_or_claim_success_after_verification_fails() {
    let mut h = Harness::make().await;
    h.return_url = "https://attacker.example/welcome".to_owned();
    h.openai().invalid_nonce = true;
    h.sign_in().await;
    h.phase("failed").await;
    let body = &h.callback_responses[0].body;
    assert!(body.contains("Sign-in couldn&#39;t finish"));
    assert!(!body.contains(r#"http-equiv="refresh""#));
    assert!(!body.contains("attacker.example"));
    assert!(h.read().is_none());
}

#[tokio::test]
async fn verifies_registration_pkce_identity_and_persists_rotating_refresh_before_concurrent_access()
 {
    let mut h = Harness::make().await;
    h.signed_in().await;
    assert_eq!(h.read().unwrap().subject, "user-test");
    assert_eq!(h.exchanged(0, "client_id").unwrap(), "oaiapp_test");
    h.seed_expired();
    let (first, second) = tokio::join!(h.auth.access(), h.auth.access());
    assert_eq!(h.openai().refreshes, 1);
    assert_eq!(first.unwrap().access_token, "access-1");
    assert_eq!(second.unwrap().refresh_token.as_deref(), Some("refresh-1"));
    assert_eq!(h.exchanged(1, "scope"), None);
    h.log_out().await;
    assert!(h.read().is_none());
}

#[tokio::test]
async fn rejects_invalid_id_token_nonce_without_saving_credentials() {
    let mut h = Harness::make().await;
    h.openai().invalid_nonce = true;
    h.sign_in().await;
    assert!(message(&h.phase("failed").await).contains("could not be verified"));
    assert!(h.read().is_none());
}

#[tokio::test]
async fn retains_identity_after_declined_sharing_but_never_admits_inference() {
    let mut h = Harness::make().await;
    h.decline_sharing();
    h.sign_in().await;
    h.phase("failed").await;
    assert!(h.read().is_some());
    assert_eq!(unwrap_err(h.auth.access().await).operation, "sharing");
    assert_eq!(h.openai().refreshes, 0);
}

#[tokio::test]
async fn clears_revoked_refresh_credentials_and_does_not_replay_them() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    h.seed_expired();
    h.openai().revoked = true;
    unwrap_err(h.auth.access().await);
    unwrap_err(h.auth.access().await);
    assert_eq!(h.openai().refreshes, 1);
    assert!(h.read().is_none());
}

#[tokio::test]
async fn preserves_credentials_through_temporary_renewal_failure_and_retries_the_latest_refresh() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    h.seed_expired();
    h.openai().transient = true;
    unwrap_err(h.auth.access().await);
    assert_eq!(
        h.read().unwrap().refresh_token.as_deref(),
        Some("initial-refresh")
    );
    h.openai().transient = false;
    let renewed = h.auth.access().await.ok().unwrap();
    assert_eq!(renewed.refresh_token.as_deref(), Some("refresh-2"));
    let openai = h.openai();
    let last = openai.exchanges.last().unwrap();
    assert_eq!(last.get("refresh_token"), Some("initial-refresh"));
}

#[tokio::test]
async fn disconnect_retains_the_remembered_account_profile_while_a_different_account_registers_afresh()
 {
    let mut h = Harness::make().await;
    h.signed_in().await;
    assert_eq!(
        h.authorized(0, "client_id").unwrap(),
        "dynamic_agent_client"
    );
    let disconnected = h.log_out().await;
    assert!(h.read().is_none());
    assert_eq!(
        h.stored_records(),
        [json!({
            "profiles": [{
                "clientId": "oaiapp_test",
                "connectionLabel": "Connection 1",
                "sharingEnabled": true,
                "redirectUri": h.authorized(0, "redirect_uri"),
                "subject": "user-test",
                "email": "hidden@example.test",
            }],
            "lastClientId": "oaiapp_test",
        })]
    );
    let sign_in = find_method(&disconnected, "chatgpt");
    assert!(
        sign_in
            .description
            .as_ref()
            .unwrap()
            .contains("hidden@example.test")
    );
    let saved = find_method(&disconnected, "chatgpt-profile:oaiapp_test");
    for method in [sign_in, saved] {
        assert_eq!(method.account_email.as_deref(), Some("hidden@example.test"));
    }
    unwrap_err(h.auth.access().await);
    assert_eq!(h.openai().refreshes, 0);
    h.set_callback_client_id("oaiapp_different_workspace");
    h.set_identity("different-user", "different@example.test");
    h.change_account().await;
    h.phase("succeeded").await;
    assert_eq!(
        h.authorized(1, "client_id").unwrap(),
        "dynamic_agent_client"
    );
    assert_eq!(
        h.exchanged(1, "client_id").unwrap(),
        "oaiapp_different_workspace"
    );
    assert_eq!(h.read().unwrap().subject, "different-user");
}

#[tokio::test]
async fn rejects_mismatched_callback_state_and_keeps_waiting_for_the_real_redirect() {
    let mut h = Harness::make().await;
    h.mismatched_state = true;
    h.sign_in().await;
    let refused = &h.callback_responses[0];
    assert!(
        refused
            .body
            .contains("does not belong to the active sign-in")
    );
    assert!(h.openai().exchanges.is_empty());
    assert!(h.stored_records().is_empty());
    assert!(h.read().is_none());
    h.mismatched_state = false;
    let waiting = h.phase("waiting").await;
    let callback = h.prepare_callback(&waiting);
    let unparsable = send(&callback, "GET // HTTP/1.1\r\n\r\n").await.unwrap();
    assert_eq!(unparsable.status, 404);
    fetch(&callback).await.unwrap();
    h.phase("succeeded").await;
    assert_eq!(h.openai().exchanges.len(), 1);
}

#[tokio::test]
async fn rejects_id_token_verification_before_saving_tokens_or_registration() {
    for failure in [
        IdentityFailure::Issuer,
        IdentityFailure::Audience,
        IdentityFailure::Signature,
    ] {
        let mut h = Harness::make().await;
        h.openai().identity_failure = Some(failure);
        h.sign_in().await;
        assert!(message(&h.phase("failed").await).contains("could not be verified"));
        assert_eq!(h.openai().exchanges.len(), 1);
        assert!(h.stored_records().is_empty());
        assert!(h.read().is_none());
    }
}

#[tokio::test]
async fn rejects_conflicting_callback_client_id_on_reauthorization() {
    for revoked in [false, true] {
        let mut h = Harness::make().await;
        h.signed_in().await;
        if revoked {
            h.auth.revoke().await.unwrap();
        }
        let before = h.stored_records();
        h.set_callback_client_id("oaiapp_untrusted_callback");
        h.sign_in().await;
        assert!(message(&h.phase("failed").await).contains("registration is incomplete"));
        assert_eq!(h.authorized(1, "client_id").unwrap(), "oaiapp_test");
        assert_eq!(h.openai().exchanges.len(), 1);
        assert_eq!(h.stored_records(), before);
        assert_eq!(h.read().is_none(), revoked);
    }
}

#[tokio::test]
async fn completes_remote_sign_in_on_the_owning_environment_and_reuses_its_exact_callback_for_reauthorization()
 {
    let mut h = Harness::make().await;
    let first = h.start_remote(None).await;
    assert!(matches!(
        first.waiting.interaction,
        Some(ProviderAuthInteraction::Browser {
            accepts_callback: Some(true),
            ..
        })
    ));
    assert!(port(&first.callback_url) >= 49_152);
    let controller = h.auth.controller.clone();
    let complete = |sign_in: &RemoteSignIn| {
        let (controller, flow_id) = (controller.clone(), sign_in.flow_id.clone());
        let callback_url = sign_in.callback_url.clone();
        async move { controller.complete("owner", &flow_id, callback_url).await }
    };
    complete(&first).await.unwrap();
    h.phase("succeeded").await;
    assert_eq!(
        h.read().unwrap().email.as_deref(),
        Some("hidden@example.test")
    );
    let second = h.start_remote(None).await;
    assert_same_callback(&second.callback_url, &first.callback_url);
    assert_eq!(h.authorized(1, "client_id").unwrap(), "oaiapp_test");
    complete(&second).await.unwrap();
    h.phase("succeeded").await;
    assert_eq!(h.openai().exchanges.len(), 2);
}

#[tokio::test]
async fn rejects_foreign_clients_and_malformed_remote_callbacks_without_consuming_the_owners_sign_in()
 {
    let mut h = Harness::make().await;
    let RemoteSignIn {
        flow_id,
        callback_url,
        ..
    } = h.start_remote(None).await;
    assert!(h.read().is_none());
    let controller = &h.auth.controller;
    let foreign = controller.complete("other-client", &flow_id, callback_url.clone());
    foreign.await.unwrap_err();
    let mut wrong_port = Url::parse(&callback_url).unwrap();
    let other = if wrong_port.port() == Some(65535) {
        65534
    } else {
        65535
    };
    wrong_port.set_port(Some(other)).unwrap();
    for invalid in [
        wrong_port.to_string(),
        callback_url.replace("/auth/callback", "/other"),
        format!("{callback_url}&state=foreign"),
        format!("{callback_url}&code=duplicate"),
        format!("{callback_url}&error=access_denied"),
        callback_url.replace("127.0.0.1", "attacker.example"),
    ] {
        let refused = controller.complete("owner", &flow_id, invalid).await;
        assert_eq!(unwrap_err(refused).operation, "complete");
    }
    assert!(h.openai().exchanges.is_empty());
    assert!(h.read().is_none());
    controller
        .complete("owner", &flow_id, callback_url)
        .await
        .unwrap();
    h.phase("succeeded").await;
}

#[tokio::test]
async fn keeps_simultaneous_remote_accounts_and_environments_independent() {
    let (mut first, mut second) = (Harness::make().await, Harness::make().await);
    second.set_identity("other-user", "other@example.test");
    second.set_callback_client_id("oaiapp_other");
    let a = first.start_remote(None).await;
    let b = second.start_remote(None).await;
    assert_ne!(
        first.authorized(0, "ext_agent_host_id"),
        second.authorized(0, "ext_agent_host_id")
    );
    let (one, two) = (&first.auth.controller, &second.auth.controller);
    let crossed = one.complete("owner", &a.flow_id, b.callback_url.clone());
    crossed.await.unwrap_err();
    one.complete("owner", &a.flow_id, a.callback_url)
        .await
        .unwrap();
    two.complete("owner", &b.flow_id, b.callback_url)
        .await
        .unwrap();
    first.phase("succeeded").await;
    second.phase("succeeded").await;
    assert_eq!(first.read().unwrap().subject, "user-test");
    assert_eq!(second.read().unwrap().subject, "other-user");
}

#[tokio::test]
async fn reconnects_after_disconnect_and_restart_with_the_same_client_and_host_on_an_available_port()
 {
    let storage = Storage::new().await;
    let mut first = Harness::make_for(INSTANCE, &storage).await;
    first.signed_in().await;
    first.log_out().await;
    let mut restarted = Harness::make_for(INSTANCE, &storage).await;
    restarted.signed_in().await;
    assert_eq!(restarted.authorized(0, "client_id").unwrap(), "oaiapp_test");
    assert_same_callback(
        &restarted.authorized(0, "redirect_uri").unwrap(),
        &first.authorized(0, "redirect_uri").unwrap(),
    );
    assert_eq!(
        restarted.exchanged(0, "redirect_uri"),
        restarted.authorized(0, "redirect_uri")
    );
    assert_eq!(restarted.read().unwrap().subject, "user-test");
}

#[tokio::test]
async fn rejects_a_different_verified_identity_during_saved_profile_reauth() {
    for disconnected in [false, true] {
        let mut h = Harness::make().await;
        h.signed_in().await;
        if disconnected {
            h.log_out().await;
        }
        let before = h.stored_records();
        h.set_identity("another-user", "another@example.test");
        h.sign_in().await;
        assert!(message(&h.phase("failed").await).contains("different ChatGPT account"));
        assert_eq!(h.stored_records(), before);
        assert_eq!(h.read().is_none(), disconnected);
    }
}

#[tokio::test]
async fn retains_both_profiles_and_reuses_the_original_accounts_client_and_callback_when_returning_from_another_account()
 {
    let storage = Storage::new().await;
    let mut first = Harness::make_for(INSTANCE, &storage).await;
    first.signed_in().await;
    let redirect_uri = first.authorized(0, "redirect_uri").unwrap();
    first.set_identity("other-user", "other@example.test");
    first.set_callback_client_id(OTHER_ACCOUNT);
    first.change_account().await;
    let changed = first.phase("succeeded").await;
    find_method(&changed, "chatgpt-profile:oaiapp_test");
    find_method(&changed, "chatgpt-profile:oaiapp_other_account");
    first.log_out().await;
    let mut restarted = Harness::make_for(INSTANCE, &storage).await;
    restarted.reconnect_profile("oaiapp_test").await;
    restarted.phase("succeeded").await;
    assert_eq!(restarted.authorized(0, "client_id").unwrap(), "oaiapp_test");
    assert_same_callback(
        &restarted.authorized(0, "redirect_uri").unwrap(),
        &redirect_uri,
    );
    assert_eq!(restarted.read().unwrap().subject, "user-test");
}

#[tokio::test]
async fn preserves_legacy_profiles_with_the_same_email_and_subject() {
    let storage = Storage::new().await;
    let mut h = Harness::make_for(INSTANCE, &storage).await;
    h.signed_in().await;
    let redirect_uri = h.authorized(0, "redirect_uri").unwrap();
    storage.rewrite(|record| {
        let mut record = record.clone();
        let profiles = record.get_mut("profiles")?.as_array_mut()?;
        let mut duplicate = profiles[0].clone();
        duplicate["clientId"] = json!("oaiapp_old_duplicate");
        profiles.insert(0, duplicate);
        Some(record)
    });
    let mut restarted = Harness::make_for(INSTANCE, &storage).await;
    let mut states = restarted.auth.controller.subscribe("owner").boxed();
    let state = loop {
        let state = within(states.next()).await.unwrap();
        if state.methods.is_some() {
            break state;
        }
    };
    assert_eq!(
        profile_ids(&state),
        [
            "chatgpt-profile:oaiapp_test",
            "chatgpt-profile:oaiapp_old_duplicate"
        ]
    );
    restarted.signed_in().await;
    assert_eq!(restarted.authorized(0, "client_id").unwrap(), "oaiapp_test");
    assert_same_callback(
        &restarted.authorized(0, "redirect_uri").unwrap(),
        &redirect_uri,
    );
    assert_eq!(restarted.stored_profiles().len(), 2);
}

#[tokio::test]
async fn keeps_distinct_verified_identities_even_when_their_email_matches() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    h.set_identity("other-user", "hidden@example.test");
    h.set_callback_client_id(OTHER_ACCOUNT);
    h.change_account().await;
    let changed = h.phase("succeeded").await;
    assert_eq!(profile_ids(&changed).len(), 2);
}

#[tokio::test]
async fn migrates_a_legacy_registration_and_retains_its_verified_identity_when_credentials_are_cleared()
 {
    let storage = Storage::new().await;
    let mut first = Harness::make_for(INSTANCE, &storage).await;
    first.signed_in().await;
    let redirect_uri = first.authorized(0, "redirect_uri").unwrap();
    storage.rewrite(|record| {
        record.get("profiles")?;
        Some(json!({ "clientId": "oaiapp_test", "redirectUri": redirect_uri }))
    });
    first.auth.revoke().await.unwrap();
    assert_eq!(
        first.stored_records(),
        [json!({
            "profiles": [{
                "clientId": "oaiapp_test",
                "connectionLabel": "Connection 1",
                "redirectUri": redirect_uri,
                "subject": "user-test",
                "email": "hidden@example.test",
            }],
            "lastClientId": "oaiapp_test",
        })]
    );
    let mut restarted = Harness::make_for(INSTANCE, &storage).await;
    restarted.set_identity("another-user", "another@example.test");
    restarted.sign_in().await;
    let failed = restarted.phase("failed").await;
    assert!(message(&failed).contains("different ChatGPT account"));
    assert!(restarted.read().is_none());
    assert_eq!(
        restarted.authorized(0, "ext_agent_host_id"),
        first.authorized(0, "ext_agent_host_id")
    );
}

#[tokio::test]
async fn declined_sharing_on_an_older_profile_does_not_replace_the_active_account() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    h.set_identity("other-user", "other@example.test");
    h.set_callback_client_id(OTHER_ACCOUNT);
    h.change_account().await;
    h.phase("succeeded").await;
    let before = h.stored_records();
    h.set_identity("user-test", "hidden@example.test");
    h.set_callback_client_id("oaiapp_test");
    h.decline_sharing();
    h.reconnect_profile("oaiapp_test").await;
    let failed = h.phase("failed").await;
    assert!(message(&failed).contains("existing ChatGPT connection is unchanged"));
    let active = before
        .iter()
        .find(|record| record["clientId"] == OTHER_ACCOUNT);
    assert!(h.read() == decode_record(active.unwrap()));
}

#[tokio::test]
async fn refresh_recovery_follows_the_machine_readable_code() {
    for (code, is_ended) in [
        ("invalid_grant", true),
        ("invalid_refresh_token", true),
        ("token_expired", true),
        ("refresh_token_expired", true),
        ("refresh_token_invalidated", true),
        ("refresh_token_reused", true),
        ("invalid_client", false),
        ("invalid_token", false),
    ] {
        let mut h = Harness::make().await;
        h.signed_in().await;
        h.seed_expired();
        h.openai().refresh_error = Some(code.to_owned());
        let error = unwrap_err(h.auth.access().await);
        assert_eq!(
            error.operation == "client",
            code == "invalid_client",
            "{code}"
        );
        assert_eq!(h.read().is_none(), is_ended, "{code}");
        let profiles = h.stored_profiles();
        assert!(
            profiles
                .iter()
                .any(|profile| profile["clientId"] == "oaiapp_test")
        );
    }
}

#[tokio::test]
async fn logout_revokes_the_latest_refresh_token_with_the_selected_client_and_clears_its_id_hint() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    let host = h.authorized(0, "ext_agent_host_id").unwrap();
    let uuid = host.strip_prefix("urn:uuid:").unwrap();
    assert!(uuid.len() == 36 && uuid::Uuid::parse_str(uuid).is_ok());
    h.seed_expired();
    h.auth.access().await.ok().unwrap();
    let state = h.log_out().await;
    assert_eq!(message(&state), "Signed out.");
    let expected = [
        ("token", "refresh-1"),
        ("token_type_hint", "refresh_token"),
        ("client_id", "oaiapp_test"),
    ];
    let expected = expected.map(|(name, value)| (name.to_owned(), value.to_owned()));
    assert_eq!(h.openai().revocations[0].0, expected);
    assert!(h.read().is_none());
    h.signed_in().await;
    assert!(h.authorized(1, "id_token_hint").is_none());
    assert_eq!(h.authorized(1, "ext_agent_host_id").unwrap(), host);
}

#[tokio::test]
async fn reauth_hints_come_from_the_selected_profile_including_after_another_profile_logs_out() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    let personal = h.read().unwrap();
    h.set_callback_client_id("oaiapp_work");
    h.set_identity("work-user", "work@example.test");
    h.change_account().await;
    h.phase("succeeded").await;
    assert!(h.authorized(1, "id_token_hint").is_none());
    assert_eq!(h.authorized(1, "login_hint"), None);
    h.log_out().await;
    h.set_callback_client_id("oaiapp_test");
    h.set_identity("user-test", "hidden@example.test");
    h.reconnect_profile("oaiapp_test").await;
    h.phase("succeeded").await;
    assert!(h.authorized(2, "id_token_hint") == personal.id_token);
    assert_eq!(h.authorized(2, "login_hint"), personal.email);
}

#[tokio::test]
async fn an_expired_initial_code_retains_the_issued_id_for_a_fresh_authorization() {
    let mut h = Harness::make().await;
    h.openai().code_error = Some("invalid_grant".to_owned());
    h.sign_in().await;
    let failed = h.phase("failed").await;
    assert!(h.read().is_none());
    find_method(&failed, "chatgpt-profile:oaiapp_test");
    h.openai().code_error = None;
    h.reconnect_profile("oaiapp_test").await;
    h.phase("succeeded").await;
    assert_eq!(h.authorized(1, "client_id").unwrap(), "oaiapp_test");
    assert_ne!(h.authorized(0, "state"), h.authorized(1, "state"));
}

#[tokio::test]
async fn removes_only_the_selected_incomplete_connection_across_restart() {
    for authenticated in [false, true] {
        let mut h = Harness::make().await;
        if authenticated {
            h.signed_in().await;
        }
        let credentials = h.read();
        let controller = h.auth.controller.clone();
        let remove = async |id: &str| controller.remove_method(id).await.expect("can remove");
        h.set_callback_client_id("oaiapp_failed");
        h.openai().code_error = Some("invalid_grant".to_owned());
        h.change_account().await;
        let failed = h.phase("failed").await;
        let method_id = "chatgpt-profile:oaiapp_failed";
        assert_eq!(find_method(&failed, method_id).can_remove, Some(true));
        h.set_callback_client_id("oaiapp_other_failed");
        h.change_account().await;
        h.phase("failed").await;
        let remote = h.start_remote(Some(method_id)).await;
        let busy = unwrap_err(remove(method_id).await);
        assert!(busy.detail.contains("Finish or cancel"));
        controller.cancel("owner", &remote.flow_id).await.unwrap();
        let removed = remove(method_id).await.unwrap();
        assert!(!profile_ids(&removed).contains(&method_id));
        find_method(&removed, "chatgpt-profile:oaiapp_other_failed");
        assert!(h.read() == credentials);
        h.set_callback_client_id("oaiapp_new_failed");
        h.change_account().await;
        let next = h.phase("failed").await;
        let mut names: Vec<&str> = profile_ids(&next)
            .iter()
            .map(|id| find_method(&next, id).name.as_str())
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), profile_ids(&next).len());
        remove("chatgpt-profile:oaiapp_new_failed").await.unwrap();
        let last = remove("chatgpt-profile:oaiapp_other_failed").await.unwrap();
        assert_eq!(profile_ids(&last).len(), usize::from(authenticated));
        let restarted = h.recreate_auth(None).await;
        restarted.controller.refresh_methods().await;
        let mut states = restarted.controller.subscribe("owner").boxed();
        assert_eq!(within(states.next()).await.unwrap().methods, last.methods);
        if authenticated {
            let saved = "chatgpt-profile:oaiapp_test";
            assert_eq!(find_method(&last, saved).can_remove, Some(false));
            unwrap_err(remove(saved).await);
            h.log_out().await;
        }
        h.openai().code_error = None;
        h.set_callback_client_id("oaiapp_test");
        h.signed_in().await;
        let last = h.authorization_requests.last().unwrap();
        assert_eq!(
            param(last, "client_id").unwrap(),
            if authenticated {
                "oaiapp_test"
            } else {
                "dynamic_agent_client"
            }
        );
    }
}

#[tokio::test]
async fn identity_only_sign_in_requests_consent_on_an_explicit_retry_then_rechecks_scopes() {
    let mut h = Harness::make().await;
    h.decline_sharing();
    h.sign_in().await;
    h.phase("failed").await;
    h.reconnect_profile("oaiapp_test").await;
    h.phase("failed").await;
    assert_eq!(h.authorized(1, "prompt").unwrap(), "consent");
    assert_eq!(h.authorized(1, "force_reconsent"), None);
    assert!(h.authorized(1, "scope").unwrap().contains(REQUIRED_SCOPE));
    unwrap_err(h.auth.access().await);
}

#[tokio::test]
async fn controller_replacement_shares_refresh_serialization_for_the_same_environment_session() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    let replacement = h.recreate_auth(None).await;
    h.seed_expired();
    let (first, second) = tokio::join!(h.auth.access(), replacement.access());
    assert_eq!(h.openai().refreshes, 1);
    let first = first.ok().unwrap();
    assert_eq!(first.refresh_token.as_deref(), Some("refresh-1"));
    assert!(first == second.ok().unwrap());
}

#[tokio::test]
async fn old_localhost_registrations_retain_their_profile_while_a_new_client_gets_its_own_identity()
{
    let mut h = Harness::make().await;
    h.signed_in().await;
    h.storage.rewrite(|record| {
        record.get("profiles")?;
        let changed = record.to_string().replace("//127.0.0.1:", "//localhost:");
        serde_json::from_str(&changed).ok()
    });
    h.set_callback_client_id("oaiapp_migrated");
    h.set_identity("new-client-subject", "hidden@example.test");
    h.sign_in().await;
    let state = h.phase("succeeded").await;
    assert_eq!(
        h.authorized(1, "client_id").unwrap(),
        "dynamic_agent_client"
    );
    let redirect_uri = Url::parse(&h.authorized(1, "redirect_uri").unwrap()).unwrap();
    assert_eq!(redirect_uri.host_str(), Some("127.0.0.1"));
    assert_eq!(h.read().unwrap().subject, "new-client-subject");
    find_method(&state, "chatgpt-profile:oaiapp_test");
    find_method(&state, "chatgpt-profile:oaiapp_migrated");
    h.signed_in().await;
    assert_eq!(h.authorized(2, "client_id").unwrap(), "oaiapp_migrated");
    assert_eq!(
        h.authorized(2, "login_hint").unwrap(),
        "hidden@example.test"
    );
    assert!(h.authorized(2, "id_token_hint").is_some());
}

#[tokio::test]
async fn transferred_profiles_reject_mismatched_identities_without_overwriting_credentials() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    let profile = h.auth.export_profile().await.ok().unwrap();
    let (destination, _storage) = h.destination().await;
    let import = async |credentials: CodexChatGptCredentials| {
        let profile = ChatGptTransferredProfile {
            credentials,
            ..profile.clone()
        };
        let stop_sessions = std::future::ready(Ok(())).boxed();
        destination.import_profile(profile, stop_sessions, ()).await
    };
    import(profile.credentials.clone()).await.unwrap();
    let original = destination.read().await.unwrap();
    let changed = |change: fn(&mut CodexChatGptCredentials)| {
        let mut credentials = profile.credentials.clone();
        change(&mut credentials);
        credentials
    };
    for credentials in [
        changed(|credentials| credentials.subject = "wrong-user".to_owned()),
        changed(|credentials| credentials.client_id = "oaiapp_wrong".to_owned()),
        changed(|credentials| credentials.id_token = Some("not-a-jwt".to_owned())),
        changed(|credentials| credentials.scopes = vec!["openid".to_owned()]),
        changed(|credentials| credentials.expires_at = 0.0),
    ] {
        assert_eq!(unwrap_err(import(credentials).await).operation, "import");
        assert!(destination.read().await.unwrap() == original);
    }
}

#[tokio::test]
async fn a_running_session_renews_its_bound_profile_but_refuses_a_replacement_sign_in() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    let profile_key = h.auth.profile_key(&h.read().unwrap());
    let first = h.recreate_auth(Some(profile_key.clone())).await;
    let second = h.recreate_auth(Some(profile_key.clone())).await;
    h.seed_expired();
    let (one, two) = tokio::join!(first.access(), second.access());
    let renewed = one.ok().unwrap();
    assert_eq!(h.openai().refreshes, 1);
    assert_eq!(renewed.access_token, "access-1");
    assert!(renewed == two.ok().unwrap());
    assert_eq!(h.auth.profile_key(&renewed), profile_key);

    // Reconnecting the same account replaces its sign-in identity, too.
    h.reconnect_profile("oaiapp_test").await;
    h.phase("succeeded").await;
    let replacement = h.read().unwrap();
    assert_eq!(replacement.client_id, renewed.client_id);
    assert_eq!(replacement.subject, renewed.subject);
    h.seed_expired();
    assert_eq!(unwrap_err(first.access().await).operation, "access");
    assert_eq!(h.openai().refreshes, 1);
    h.auth.revoke().await.unwrap();
    assert_eq!(unwrap_err(second.access().await).operation, "access");
    assert!(h.read().is_none());
}

const BROKER_ENVIRONMENT: &str = "00000000-0000-4000-8000-000000000001";

/// What stands in for the real OpenAI addresses in `makeRenewalBroker`.
async fn renewal(
    request: HttpRequest,
    refresh_tokens: Arc<Mutex<Vec<String>>>,
    pause: Pause,
    pauses: bool,
) -> HttpResponse {
    if request.url.ends_with("openid-configuration") {
        let answer = json!({
            "issuer": "https://auth.openai.com",
            "authorization_endpoint": "https://auth.openai.com/authorize",
            "token_endpoint": "https://auth.openai.com/token",
            "jwks_uri": "https://auth.openai.com/jwks",
        });
        return json_response(200, &answer);
    }
    assert_eq!(request.url, "https://auth.openai.com/token");
    let body = Form::parse(&request.body);
    lock(&refresh_tokens).push(body.get("refresh_token").unwrap().to_owned());
    pause.entered.notify_one();
    if pauses {
        pause.release.notified().await;
    }
    json_response(
        200,
        &json!({
            "access_token": "renewed-access",
            "refresh_token": "rotated-refresh",
            "expires_in": 3600,
            "token_type": "Bearer",
            "scope": "chatgpt.tokens.use.direct",
        }),
    )
}

struct RenewalBroker {
    auth: ChatGptAuth,
    broker: CodexManagedTokenBroker,
    endpoint: String,
    request: Value,
    refresh_tokens: Arc<Mutex<Vec<String>>>,
    pause: Pause,
    _scope: Scoped,
    _storage: Arc<Storage>,
}

impl RenewalBroker {
    async fn make(pauses: bool) -> Self {
        let storage = Storage::of(BROKER_ENVIRONMENT).await;
        let credentials = json!({
            "clientId": "oaiapp_broker",
            "subject": "broker-user",
            "idToken": "broker-sign-in",
            "email": null,
            "accessToken": "expired-access",
            "refreshToken": "single-use-refresh",
            "expiresAt": 0,
            "earliestRefreshAt": null,
            "scopes": ["chatgpt.tokens.use.direct"],
        });
        provider_credential_store::make(&storage.secrets, "codex-chatgpt", INSTANCE)
            .set(credentials.to_string().as_bytes())
            .unwrap();
        let (pause, refresh_tokens) = (Pause::default(), Arc::<Mutex<Vec<String>>>::default());
        let (held, spent) = (pause.clone(), Arc::clone(&refresh_tokens));
        let services = CodexChatGptAuthServices {
            client: ChatGptAuthClient {
                http: http_client(move |request| {
                    renewal(request, Arc::clone(&spent), held.clone(), pauses)
                }),
                ..ChatGptAuthClient::live()
            },
            secrets: Arc::clone(&storage.secrets),
            environment: storage.environment.clone(),
        };
        let options = CodexChatGptAuthOptions {
            instance_id: INSTANCE.to_owned(),
            discovery_url: None,
            resource: None,
            default_return_url: None,
            reconnect_profile: None,
            expected_profile_key: None,
        };
        let scope = Scoped::make();
        let auth = make_codex_chat_gpt_auth(options, services.clone(), &scope.0).await;
        let auth = auth.ok().unwrap();
        let profile_key = auth.profile_key(&decode_record(&credentials).unwrap());
        let access = chat_gpt_auth_access(services);
        let broker = CodexManagedTokenBroker::make(BROKER_ENVIRONMENT, access);
        Self {
            auth,
            endpoint: broker.endpoint().unwrap(),
            broker,
            request: json!({
                "version": 1,
                "instanceId": INSTANCE,
                "environmentId": BROKER_ENVIRONMENT,
                "profileKey": profile_key,
            }),
            refresh_tokens,
            pause,
            _scope: scope,
            _storage: storage,
        }
    }
}

/// Regression #16132: a renewal must outlive the Codex helper that asked for it, because the
/// refresh token it spends is single-use.
#[tokio::test]
async fn server_owned_renewal_persists_rotated_credentials_after_the_helper_disconnects() {
    let h = RenewalBroker::make(true).await;
    let saved_refresh_token = async || {
        let saved = h.auth.read().await.unwrap();
        saved.unwrap().refresh_token.unwrap()
    };
    let mut client = connect(&h.endpoint).await;
    let request = format!("{}\n", h.request);
    client.write_all(request.as_bytes()).await.unwrap();
    within(h.pause.entered.notified()).await;
    drop(client);
    assert_eq!(saved_refresh_token().await, "single-use-refresh");
    h.pause.release.notify_one();
    within(h.broker.await_idle()).await;
    assert_eq!(saved_refresh_token().await, "rotated-refresh");
    assert_eq!(
        h.auth.access().await.ok().unwrap().access_token,
        "renewed-access"
    );
    assert_eq!(*lock(&h.refresh_tokens), ["single-use-refresh"]);
    h.broker.close().await;
}

#[tokio::test]
async fn the_private_broker_refuses_another_environment_instance_or_sign_in_profile() {
    let h = RenewalBroker::make(false).await;
    for (member, other) in [
        (
            "environmentId",
            "00000000-0000-4000-8000-000000000002".to_owned(),
        ),
        ("instanceId", "another-instance".to_owned()),
        ("profileKey", "0".repeat(64)),
    ] {
        let mut request = h.request.clone();
        request[member] = json!(other);
        assert_eq!(
            within(ask(&h.endpoint, &request.to_string())).await,
            "",
            "{member}"
        );
    }
    within(h.broker.await_idle()).await;
    assert!(lock(&h.refresh_tokens).is_empty());
    let answer = within(ask(&h.endpoint, &h.request.to_string())).await;
    let answer: Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(answer, json!({ "token": "renewed-access" }));
    within(h.broker.await_idle()).await;
    assert_eq!(*lock(&h.refresh_tokens), ["single-use-refresh"]);
    h.broker.close().await;
}

// The cases below have no counterpart in the TS test file.

#[tokio::test]
async fn a_renewal_whose_caller_goes_away_still_saves_the_rotated_token() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    h.seed_expired();
    let pause = Pause::default();
    h.openai().pause = Some(pause.clone());
    let auth = h.auth.clone();
    let caller = tokio::spawn(async move { auth.access().await.is_ok() });
    within(pause.entered.notified()).await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    pause.release.notify_one();
    // The second caller waits for the renewal that the first one left behind.
    let renewed = within(h.auth.access()).await.ok().unwrap();
    assert_eq!(renewed.access_token, "access-1");
    assert_eq!(
        h.read().unwrap().refresh_token.as_deref(),
        Some("refresh-1")
    );
    assert_eq!(h.openai().refreshes, 1);
}

#[cfg(unix)]
#[tokio::test]
async fn a_renewal_that_cannot_be_saved_fails_without_naming_a_token() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    h.seed_expired();
    let pause = Pause::default();
    h.openai().pause = Some(pause.clone());
    let auth = h.auth.clone();
    let access = tokio::spawn(async move { unwrap_err(auth.access().await) });
    within(pause.entered.notified()).await;
    let _refused = h.storage.refuse_writes();
    pause.release.notify_one();
    let error = within(access).await.unwrap();
    assert_eq!(error.operation, "save");
    assert_eq!(error.detail, "Could not save the ChatGPT connection.");
    let text = format!("{error:?} {error}");
    for secret in ["access-1", "refresh-1", "initial-refresh", "initial-access"] {
        assert!(!text.contains(secret), "{secret}");
    }
}

#[tokio::test]
async fn a_renewal_without_an_answer_ends_after_twenty_seconds_and_keeps_the_connection() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    h.seed_expired();
    let pause = Pause::default();
    h.openai().pause = Some(pause.clone());
    let auth = h.auth.clone();
    let access = tokio::spawn(async move { unwrap_err(auth.access().await) });
    within(pause.entered.notified()).await;
    h.clock.adjust(19_999);
    tokio::task::yield_now().await;
    assert!(!access.is_finished());
    h.clock.adjust(1);
    let error = within(access).await.unwrap();
    assert_eq!(error.operation, "refresh");
    assert_eq!(
        error.detail,
        "Could not renew the ChatGPT connection. Retry, or sign in again."
    );
    assert_eq!(
        h.read().unwrap().refresh_token.as_deref(),
        Some("initial-refresh")
    );
}

#[tokio::test]
async fn cancelling_while_the_code_is_exchanged_tells_the_browser_and_saves_nothing() {
    let mut h = Harness::make().await;
    let pause = Pause::default();
    h.openai().pause = Some(pause.clone());
    let callback = h.start_local(None).await;
    let flow_id = h.phase("waiting").await.flow_id.unwrap();
    let address = callback.clone();
    let browser = tokio::spawn(async move { fetch(&address).await });
    within(pause.entered.notified()).await;
    let repeated = fetch(&callback).await.unwrap();
    assert_eq!(repeated.status, 410);
    assert_eq!(repeated.body, "Sign-in is no longer active.");
    within(h.auth.controller.cancel("owner", &flow_id))
        .await
        .unwrap();
    pause.release.notify_one();
    let page = within(browser).await.unwrap().unwrap();
    assert!(page.body.contains("Sign-in couldn&#39;t finish"));
    assert!(fetch(&callback).await.is_err());
    assert!(h.stored_records().is_empty());
}

#[tokio::test]
async fn the_callback_listener_answers_only_the_redirect_of_this_sign_in() {
    let mut h = Harness::make().await;
    let callback = h.start_local(None).await;
    let target = format!("{}?{}", callback.path(), callback.query().unwrap());
    let request = |line: &str| format!("{line} HTTP/1.1\r\nhost: callback\r\n\r\n");
    for line in [format!("POST {target}"), "GET /auth/other".to_owned()] {
        let answer = send(&callback, &request(&line)).await.unwrap();
        assert_eq!((answer.status, answer.body.as_str()), (404, ""), "{line}");
    }
    for query in ["", "?state=foreign&code=stolen"] {
        let line = format!("GET /auth/callback{query}");
        let answer = send(&callback, &request(&line)).await.unwrap();
        assert_eq!(answer.status, 400);
        assert_eq!(
            answer.body,
            "This response does not belong to the active sign-in."
        );
    }
    assert!(h.openai().exchanges.is_empty());
    assert_eq!(fetch(&callback).await.unwrap().status, 200);
    h.phase("succeeded").await;
}

#[tokio::test]
async fn a_declined_sign_in_says_so() {
    let mut h = Harness::make().await;
    let callback = h.start_local(None).await;
    let page = fetch(&declined(&callback)).await.unwrap();
    assert!(page.body.contains("Sign-in couldn&#39;t finish"));
    assert_eq!(
        message(&h.phase("failed").await),
        "ChatGPT sign-in was declined. Sign in again when you are ready."
    );
    assert!(h.openai().exchanges.is_empty());
}

/// The redirect of a user who declined.
fn declined(callback: &Url) -> Url {
    let state = param(callback, "state").unwrap();
    let mut declined = callback.clone();
    declined
        .query_pairs_mut()
        .clear()
        .extend_pairs([("error", "access_denied"), ("state", state.as_str())]);
    declined
}

#[tokio::test]
async fn a_redirect_pasted_while_the_listener_is_open_ends_the_sign_in() {
    let mut h = Harness::make().await;
    let callback = h.start_local(None).await;
    let flow_id = h.phase("waiting").await.flow_id.unwrap();
    let pasted = declined(&callback).to_string();
    let controller = h.auth.controller.clone();
    within(controller.complete("owner", &flow_id, pasted))
        .await
        .unwrap();
    h.phase("failed").await;
    assert!(fetch(&callback).await.is_err());
}

#[tokio::test]
async fn a_connection_that_says_nothing_does_not_hold_up_the_redirect() {
    let mut h = Harness::make().await;
    let callback = h.start_local(None).await;
    let address = ("127.0.0.1", callback.port().unwrap());
    let _silent = tokio::net::TcpStream::connect(address).await.unwrap();
    assert_eq!(fetch(&declined(&callback)).await.unwrap().status, 200);
    h.phase("failed").await;
}

#[tokio::test]
async fn refuses_a_connection_that_is_not_a_bearer_token() {
    let mut h = Harness::make().await;
    h.openai().token_type = "DPoP".to_owned();
    h.sign_in().await;
    assert_eq!(
        message(&h.phase("failed").await),
        "ChatGPT returned an unsupported connection. Sign in again."
    );
    assert!(h.stored_records().is_empty());
}

#[tokio::test]
async fn logout_retries_a_failing_revocation_and_then_signs_out_locally() {
    let unconfirmed = "Signed out locally. Remote revocation could not be confirmed. Disconnect the app in ChatGPT Settings.";
    let pauses = [Duration::from_millis(250), Duration::from_secs(1)];
    for (statuses, requests, expected) in [
        (vec![503], 3, unconfirmed),
        (vec![503, 200], 2, "Signed out."),
        (vec![400], 1, unconfirmed),
    ] {
        let mut h = Harness::make().await;
        h.signed_in().await;
        h.openai().revocation_statuses = statuses;
        let state = h.log_out().await;
        assert_eq!(message(&state), expected);
        assert_eq!(h.openai().revocations.len(), requests);
        assert_eq!(*lock(&h.clock.pauses), pauses[..requests - 1]);
        assert!(h.read().is_none());
    }
}

#[tokio::test]
async fn keys_that_do_not_decode_leave_the_ones_read_before_in_use() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    let original = h.openai().signing_key.clone();
    h.openai().signing_key = SigningKey::new("rotated", 2);
    h.openai().published_keys = Some(json!([{ "kty": "RSA", "n": "AB", "e": "AQAB" }]));
    h.sign_in().await;
    assert!(message(&h.phase("failed").await).contains("could not be verified"));
    assert_eq!(h.openai().jwks_requests, 2);
    h.openai().signing_key = original;
    h.signed_in().await;
    assert_eq!(h.openai().jwks_requests, 2);
}

#[tokio::test]
async fn keys_that_do_not_arrive_end_the_sign_in_after_five_seconds() {
    let mut h = Harness::make().await;
    let pause = Pause::default();
    h.openai().jwks_pause = Some(pause.clone());
    let callback = h.start_local(None).await;
    let browser = tokio::spawn(async move { fetch(&callback).await });
    within(pause.entered.notified()).await;
    h.clock.adjust(4_999);
    tokio::task::yield_now().await;
    assert!(!browser.is_finished());
    h.clock.adjust(1);
    let page = within(browser).await.unwrap().unwrap();
    assert!(page.body.contains("Sign-in couldn&#39;t finish"));
    assert!(message(&h.phase("failed").await).contains("could not be verified"));
    assert!(h.stored_records().is_empty());
}

/// The sign-in service over one ChatGPT instance with no sessions.
struct OneInstance {
    auth: Arc<ChatGptAuth>,
    changes: broadcast::Sender<()>,
    /// Where the first stop of the sessions waits.
    stopping: AtomicBool,
    entered: Notify,
    proceed: Notify,
}

impl ProviderAuthInstances for OneInstance {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderAuthInstance> {
        Some(ProviderAuthInstance {
            instance_id: instance_id.to_owned(),
            auth: Some(Arc::clone(&self.auth) as Arc<dyn ProviderAuthController>),
        })
    }

    fn list_instances(&self) -> Vec<ProviderAuthInstance> {
        self.get_instance(INSTANCE).into_iter().collect()
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        self.changes.subscribe()
    }
}

struct Stops(Arc<OneInstance>);

impl ProviderAuthProjections for Stops {
    fn get_recovery_thread_ids(
        &self,
        _kind: RecoveryKind,
    ) -> BoxFuture<'static, Option<Vec<String>>> {
        let world = Arc::clone(&self.0);
        async move {
            if !world.stopping.swap(true, Ordering::SeqCst) {
                world.entered.notify_one();
                world.proceed.notified().await;
            }
            Some(Vec::new())
        }
        .boxed()
    }

    fn get_thread_records(&self, _thread_id: &str) -> BoxFuture<'static, Option<Vec<Value>>> {
        std::future::ready(None).boxed()
    }
}

impl ProviderAuthSessions for Stops {
    fn release(
        &self,
        _input: ReleaseProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        std::future::ready(Ok(())).boxed()
    }

    fn close_instance(&self, _: &str) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        std::future::ready(Ok(())).boxed()
    }
}

fn service_over(auth: ChatGptAuth) -> (ProviderAuthService, Arc<OneInstance>) {
    let world = Arc::new(OneInstance {
        auth: Arc::new(auth),
        changes: broadcast::channel(1).0,
        stopping: AtomicBool::new(false),
        entered: Notify::new(),
        proceed: Notify::new(),
    });
    let service = make_provider_auth_service(
        Arc::clone(&world) as Arc<dyn ProviderAuthInstances>,
        Arc::new(Stops(Arc::clone(&world))),
        Arc::new(Stops(Arc::clone(&world))),
    );
    (service, world)
}

#[tokio::test]
async fn an_import_dropped_while_another_sign_in_holds_the_connection_changes_nothing() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    let profile = h.auth.export_profile().await.ok().unwrap();
    let (destination, _storage) = h.destination().await;
    let (service, _world) = service_over(destination.clone());
    let options = ProviderAuthStartOptions {
        callback_mode: Some("client".to_owned()),
        return_url: Some(h.return_url.clone()),
        ..Default::default()
    };
    let started = destination.controller.start("client-b", options).await;
    let flow_id = started.unwrap().flow_id.unwrap();
    within(
        destination
            .controller
            .subscribe("client-b")
            .filter(|state| std::future::ready(state.phase == "waiting"))
            .boxed()
            .next(),
    )
    .await
    .unwrap();

    let mut abandoned = service.import_profile(INSTANCE, profile).boxed();
    assert!(futures::poll!(&mut abandoned).is_pending());
    tokio::task::yield_now().await;
    drop(abandoned);
    within(destination.controller.cancel("client-b", &flow_id))
        .await
        .unwrap();
    // Behind whoever still waits for the connection.
    drop(within(destination.connection.permit()).await.unwrap());

    assert!(destination.read().await.unwrap().is_none());
}

#[tokio::test]
async fn an_import_dropped_after_it_began_still_finishes_before_the_next_change() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    let profile = h.auth.export_profile().await.ok().unwrap();
    let (destination, _storage) = h.destination().await;
    let (service, world) = service_over(destination.clone());
    let importing = service.clone();
    let import = tokio::spawn(async move { importing.import_profile(INSTANCE, profile).await });
    within(world.entered.notified()).await;
    import.abort();
    assert!(within(import).await.is_err());

    let input = ProviderAuthStartInput {
        instance_id: INSTANCE.to_owned(),
        method_id: None,
        return_url: None,
        callback_mode: None,
    };
    let mut next = service.start(input, "client-b").boxed();
    assert!(futures::poll!(&mut next).is_pending());
    drop(next);
    world.proceed.notify_one();
    drop(within(destination.connection.permit()).await.unwrap());

    assert!(destination.read().await.unwrap().is_some());
}
