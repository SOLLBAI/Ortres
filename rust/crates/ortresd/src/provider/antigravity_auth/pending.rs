#![allow(dead_code)]

//! Port of `apps/server/src/provider/AntigravityAuth.ts` lines 492–717 (part 2): answering,
//! cancelling and undoing a sign-in, watching its state, and closing the service.

use std::collections::HashMap;

use futures::Stream;
use serde_json::json;

use super::*;
use crate::antigravity_auth_support::rule_copies_json::antigravity_login_response;
use crate::antigravity_callback::{
    AntigravityPendingCallback, forward_antigravity_callback, validate_antigravity_callback_url,
};
use crate::list_folders::is_js_space;

const LOGOUT_TIMEOUT_MS: u64 = 90_000;
const LOGOUT_FAILED_MESSAGE: &str = "Antigravity sign-out failed. Try again.";

/// `ProviderAuthCompleteInput` without its instance ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderAuthCompleteInput {
    pub flow_id: String,
    pub callback_url: String,
}

/// `ProviderAuthRespondInput["response"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderAuthResponse {
    Credentials {
        values: HashMap<String, String>,
    },
    /// Any other `type`.
    Other,
}

/// `ProviderAuthRespondInput` without its instance ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderAuthRespondInput {
    pub flow_id: String,
    pub interaction_id: String,
    pub response: ProviderAuthResponse,
}

/// What a sign-out still has to stop, whether it finished, failed, expired or was interrupted.
struct SignOutScope<Runtime> {
    flow: Option<AuthFlow>,
    stopped: bool,
    runtime: Option<Arc<Runtime>>,
}

impl<Runtime: AntigravityAuthRuntime> AntigravityAuth<Runtime> {
    /// The state of a flow that may have ended since `last` was read.
    fn flow_state(&self, last: ProviderAuthState) -> ProviderAuthState {
        let snapshot = self.0.snapshot.borrow();
        if snapshot.state.flow_id == last.flow_id {
            snapshot.state.clone()
        } else {
            last
        }
    }

    /// `controller.complete`.
    pub async fn complete(
        &self,
        owner_session_id: &str,
        input: &ProviderAuthCompleteInput,
    ) -> Result<ProviderAuthState, ProviderSetupError> {
        let (state, forwarded) = {
            let mut control = self.0.lock.lock().await;
            let flow =
                self.require_flow(&mut control, owner_session_id, &input.flow_id, "complete")?;
            let pending = match &flow.pending {
                Some(pending) if !flow.callback_sent => AntigravityPendingCallback {
                    redirect_uri: pending.redirect_uri.clone(),
                    state: pending.state.clone(),
                },
                _ => {
                    return Err(self.setup_error(
                        "complete",
                        if flow.callback_sent {
                            "The sign-in response was already sent. Wait for Google to finish."
                        } else {
                            "Wait for the Google sign-in link before you send a redirect URL."
                        },
                    ));
                }
            };
            let instance_id = self.0.options.instance_id.clone();
            let callback =
                validate_antigravity_callback_url(&instance_id, &pending, &input.callback_url)?;
            flow.callback_sent = true;
            self.publish_verifying(flow);
            let forward =
                match &self.0.options.forward_callback {
                    Some(forward_callback) => forward_callback(callback),
                    None => Box::pin(async move {
                        forward_antigravity_callback(&instance_id, &callback).await
                    }),
                };
            let (sent, forwarded) = oneshot::channel();
            let auth = self.clone();
            let flow_id = flow.id.clone();
            flow.forwarding = Some(AuthFiber::fork(|interrupted| async move {
                let result = tokio::select! {
                    biased;
                    () = interrupted => return,
                    result = forward => result,
                };
                if result.is_err() {
                    // stop_flow interrupts this fiber, so it runs from a sibling task.
                    tokio::spawn(async move {
                        auth.stop_flow(
                            &flow_id,
                            ProviderAuthPhase::Failed,
                            FORWARDING_FAILED_MESSAGE,
                        )
                        .await
                    });
                }
                let _ = sent.send(result);
            }));
            (flow.state.clone(), forwarded)
        };
        match forwarded.await {
            Ok(Ok(())) => Ok(self.flow_state(state)),
            Ok(Err(_)) | Err(_) => Err(self.setup_error("complete", FORWARDING_FAILED_MESSAGE)),
        }
    }

    fn publish_verifying(&self, flow: &mut AuthFlow) {
        self.publish_flow(flow, |state| {
            state.phase = ProviderAuthPhase::Verifying;
            state.authorization_url = None;
            state.message = Some("Waiting for Google to finish sign-in.".to_owned());
        });
    }

    /// `controller.respond`.
    pub async fn respond(
        &self,
        owner_session_id: &str,
        input: &ProviderAuthRespondInput,
    ) -> Result<ProviderAuthState, ProviderSetupError> {
        let mut control = self.0.lock.lock().await;
        let flow = self.require_flow(&mut control, owner_session_id, &input.flow_id, "respond")?;
        let (pending, submit_code) = match (&flow.pending, &flow.submit_code) {
            (Some(pending), Some(submit_code)) if !flow.callback_sent => (pending, submit_code),
            _ => {
                return Err(self.setup_error(
                    "respond",
                    if flow.callback_sent {
                        "The sign-in response was already sent. Wait for Google to finish."
                    } else {
                        "Wait for the Google sign-in link before you send a code."
                    },
                ));
            }
        };
        let response = match &input.response {
            ProviderAuthResponse::Credentials { values } if input.interaction_id == flow.id => {
                let code = values.get(LOGIN_CODE_FIELD).map_or("", String::as_str);
                antigravity_login_response(pending, code)
            }
            _ => None,
        };
        let Some(response) = response else {
            return Err(self.setup_error(
                "respond",
                "Paste the code from the Antigravity page, or that page's full URL.",
            ));
        };
        let submitted = submit_code(response);
        flow.callback_sent = true;
        submitted.await;
        self.publish_verifying(flow);
        Ok(flow.state.clone())
    }

    /// `controller.cancel`.
    pub async fn cancel(
        &self,
        owner_session_id: &str,
        flow_id: &str,
    ) -> Result<ProviderAuthState, ProviderSetupError> {
        let state = {
            let mut control = self.0.lock.lock().await;
            self.require_flow(&mut control, owner_session_id, flow_id, "cancel")?
                .state
                .clone()
        };
        let stopped = self
            .stop_flow(
                flow_id,
                ProviderAuthPhase::Cancelled,
                "Google sign-in was cancelled.",
            )
            .await;
        Ok(stopped.unwrap_or_else(|| self.flow_state(state)))
    }

    /// `controller.logout`. It finishes even if the caller goes away.
    pub async fn logout(
        &self,
        stop_sessions: BoxFuture<'static, Result<(), ProviderSetupError>>,
    ) -> Result<ProviderAuthState, ProviderSetupError> {
        let finished = {
            let mut control = self.0.lock.lock().await;
            if !matches!(control.operation, AuthOperation::Idle | AuthOperation::Auth) {
                return Err(self.setup_error("logout", "Antigravity setup is already stopping."));
            }
            control.operation = AuthOperation::Logout;
            let mut flow = control.active_flow.take();
            if let Some(flow) = &mut flow {
                flow.pending = None;
                self.publish_flow(flow, |state| {
                    state.phase = ProviderAuthPhase::Cancelled;
                    state.authorization_url = None;
                    state.expires_at = None;
                    state.message = Some("Google sign-in was cancelled by sign-out.".to_owned());
                });
            }
            let (finish, finished) = oneshot::channel();
            let auth = self.clone();
            control.logout = Some(AuthFiber::fork(|interrupted| async move {
                let _ = finish.send(auth.run_logout(flow, stop_sessions, interrupted).await);
            }));
            finished
        };
        finished
            .await
            .unwrap_or_else(|_| Err(self.setup_error("logout", LOGOUT_FAILED_MESSAGE)))
    }

    async fn stop_remaining(&self, scope: &mut SignOutScope<Runtime>) {
        if let Some(flow) = &mut scope.flow {
            for fiber in [&mut flow.forwarding, &mut flow.fiber] {
                if let Some(running) = fiber {
                    running.interrupt().await;
                    *fiber = None;
                }
            }
        }
        self.stop_owned_processes().await;
        scope.stopped = true;
    }

    async fn sign_out(
        &self,
        stop_sessions: BoxFuture<'static, Result<(), ProviderSetupError>>,
        scope: &mut SignOutScope<Runtime>,
    ) -> Result<(), AntigravityAuthFailure> {
        let stopped = stop_sessions.await;
        self.stop_remaining(scope).await;
        stopped?;
        let runtime = (self.0.options.make_runtime)(None).await?;
        scope.runtime = Some(Arc::clone(&runtime));
        let initialized = runtime.initialize().await?;
        let supported = initialized
            .pointer("/agentCapabilities/auth/logout")
            .is_some_and(|logout| !logout.is_null());
        if !supported {
            return Err(self
                .setup_error(
                    "logout",
                    "This Antigravity version does not support sign-out. Update the provider.",
                )
                .into());
        }
        runtime.request("logout", json!({})).await?;
        (self.0.options.on_signed_out)().await;
        Ok(())
    }

    async fn run_logout(
        self,
        flow: Option<AuthFlow>,
        stop_sessions: BoxFuture<'static, Result<(), ProviderSetupError>>,
        interrupted: BoxFuture<'static, ()>,
    ) -> Result<ProviderAuthState, ProviderSetupError> {
        let expired = (self.0.options.clock.sleep)(Duration::from_millis(LOGOUT_TIMEOUT_MS));
        let mut scope = SignOutScope {
            flow,
            stopped: false,
            runtime: None,
        };
        let result = tokio::select! {
            biased;
            () = interrupted => Err(AntigravityAuthFailure::Other),
            result = self.sign_out(stop_sessions, &mut scope) => result,
            () = expired => {
                Err(self.setup_error("logout", "Antigravity sign-out timed out.").into())
            }
        };
        if !scope.stopped {
            self.stop_remaining(&mut scope).await;
        }
        if let Some(runtime) = scope.runtime.take() {
            runtime.close().await;
        }
        let (phase, message) = match &result {
            Ok(()) => (ProviderAuthPhase::Idle, "Signed out of Google."),
            Err(_) => (ProviderAuthPhase::Failed, LOGOUT_FAILED_MESSAGE),
        };
        let state = ProviderAuthState {
            phase,
            message: Some(message.to_owned()),
            ..empty_state(&self.0.options.instance_id)
        };
        {
            let mut control = self.0.lock.lock().await;
            control.operation = AuthOperation::Idle;
            self.0.freed.notify_waiters();
            self.0.snapshot.send_replace(AuthSnapshot {
                owner_session_id: None,
                state: state.clone(),
                code_login: false,
            });
        }
        match result {
            Ok(()) => Ok(state),
            Err(AntigravityAuthFailure::Setup(error)) => Err(error),
            Err(_) => Err(self.setup_error("logout", LOGOUT_FAILED_MESSAGE)),
        }
    }

    /// `controller.subscribe`: the current state, then each change until the service closes. A slow
    /// reader skips to the latest state.
    pub fn subscribe(
        &self,
        owner_session_id: &str,
    ) -> impl Stream<Item = ProviderAuthState> + Send + 'static {
        let mut snapshots = self.0.snapshot.subscribe();
        snapshots.mark_changed();
        let closed = self.0.closed.subscribe();
        let owner_session_id = owner_session_id.to_owned();
        futures::stream::unfold(
            (snapshots, closed, owner_session_id),
            |(mut snapshots, mut closed, owner_session_id)| async move {
                tokio::select! {
                    biased;
                    _ = closed.wait_for(|closed| *closed) => return None,
                    changed = snapshots.changed() => changed.ok()?,
                }
                let state = subscribed_state(&snapshots.borrow_and_update(), &owner_session_id);
                Some((state, (snapshots, closed, owner_session_id)))
            },
        )
    }

    /// The scope finalizer of `makeAntigravityAuth`.
    pub async fn close(&self) {
        let (flow, logout) = {
            let mut control = self.0.lock.lock().await;
            control.operation = AuthOperation::Closed;
            (control.active_flow.take(), control.logout.take())
        };
        if let Some(mut logout) = logout {
            logout.interrupt().await;
            // An interrupted sign-out reopens admission.
            self.0.lock.lock().await.operation = AuthOperation::Closed;
        }
        if let Some(flow) = flow {
            for mut fiber in [flow.forwarding, flow.fiber].into_iter().flatten() {
                fiber.interrupt().await;
            }
        }
        self.stop_owned_processes().await;
        self.0.closed.send_replace(true);
        self.0.freed.notify_waiters();
    }

    /// `onSignedInElsewhere`: clears a sign-in that failed or was cancelled.
    pub async fn on_signed_in_elsewhere(&self) {
        let control = self.0.lock.lock().await;
        if control.active_flow.is_some() || control.operation != AuthOperation::Idle {
            return;
        }
        self.0.snapshot.send_if_modified(|snapshot| {
            let ended = matches!(
                snapshot.state.phase,
                ProviderAuthPhase::Failed | ProviderAuthPhase::Cancelled
            );
            if ended {
                *snapshot = AuthSnapshot {
                    owner_session_id: None,
                    state: empty_state(&self.0.options.instance_id),
                    code_login: false,
                };
            }
            ended
        });
    }
}

fn subscribed_state(snapshot: &AuthSnapshot, owner_session_id: &str) -> ProviderAuthState {
    let mut state = visible_snapshot(snapshot, owner_session_id);
    let interaction = match (&state.authorization_url, &state.flow_id) {
        (Some(url), Some(flow_id)) if state.phase == ProviderAuthPhase::Waiting => {
            if snapshot.code_login {
                json!({
                    "type": "credentials",
                    "id": flow_id,
                    "fields": [{
                        "name": LOGIN_CODE_FIELD,
                        "label": "Code from the Antigravity page",
                        "secret": false,
                    }],
                })
            } else {
                json!({
                    "type": "browser",
                    "id": flow_id,
                    "url": url,
                    "requiresConsent": false,
                    "acceptsCallback": true,
                })
            }
        }
        _ => Value::Null,
    };
    state.credential_owner = Some("provider");
    state.interaction = Some(interaction);
    state
}

/// `controller.isLogoutPrompt`.
pub fn is_logout_prompt(text: &str, has_attachments: bool) -> bool {
    !has_attachments && text.trim_matches(is_js_space) == "/logout"
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::StreamExt;
    use pretty_assertions::assert_eq;

    use super::super::tests::*;
    use super::*;

    const PREVIOUS: &[&str] = &["previous-account-model"];

    impl Harness {
        async fn complete(
            &self,
            owner: &str,
            flow_id: &str,
            callback_url: &str,
        ) -> Result<ProviderAuthState, ProviderSetupError> {
            let input = ProviderAuthCompleteInput {
                flow_id: flow_id.to_owned(),
                callback_url: callback_url.to_owned(),
            };
            self.auth.complete(owner, &input).await
        }

        /// Starts a flow and waits for its link.
        async fn waiting(&self) -> String {
            let flow_id = self.start().await.flow_id.unwrap();
            self.phase(ProviderAuthPhase::Waiting).await;
            flow_id
        }

        async fn subscribed(
            &self,
            owner: &str,
            matches: impl Fn(&ProviderAuthState) -> bool,
        ) -> ProviderAuthState {
            let states = self.auth.subscribe(owner);
            tokio::pin!(states);
            loop {
                let state = states.next().await.unwrap();
                if matches(&state) {
                    return state;
                }
            }
        }
    }

    fn no_sessions() -> BoxFuture<'static, Result<(), ProviderSetupError>> {
        Box::pin(async { Ok(()) })
    }

    fn setup_failure(operation: &str, detail: &str) -> ProviderSetupError {
        ProviderSetupError {
            instance_id: "antigravity-auth-test".to_owned(),
            operation: operation.to_owned(),
            detail: detail.to_owned(),
        }
    }

    fn chat_stop(events: &Events) -> StopProcessFn {
        let events = events.clone();
        Arc::new(move || {
            events.push("chat-close");
            Box::pin(async {})
        })
    }

    #[tokio::test]
    async fn accepts_a_delayed_duplicate_after_callback_completion_starts() {
        let harness = harness(HarnessOptions::default());
        let flow_id = harness.waiting().await;
        harness
            .complete(OWNER, &flow_id, CALLBACK_URL)
            .await
            .unwrap();
        harness
            .receive_authorization_url(AUTHORIZATION_URL)
            .await
            .unwrap();
        harness.authenticated.set(Ok(()));
        harness.discovered.set(Ok(()));
        harness.phase(ProviderAuthPhase::Succeeded).await;
    }

    #[tokio::test]
    async fn signs_in_through_the_clis_code_login_then_authenticates_a_fresh_process() {
        let harness = harness(HarnessOptions {
            code_login: true,
            ..HarnessOptions::default()
        });
        let flow_id = harness.start().await.flow_id.unwrap();
        let waiting = harness
            .subscribed(OWNER, |state| state.phase == ProviderAuthPhase::Waiting)
            .await;
        assert_eq!(waiting.authorization_url.as_deref(), Some(LOGIN_URL));
        assert_eq!(waiting.interaction.unwrap()["type"], "credentials");
        let respond = |code: &str| {
            let input = ProviderAuthRespondInput {
                flow_id: flow_id.clone(),
                interaction_id: flow_id.clone(),
                response: ProviderAuthResponse::Credentials {
                    values: HashMap::from([("code".to_owned(), code.to_owned())]),
                },
            };
            let auth = harness.auth.clone();
            async move { auth.respond(OWNER, &input).await }
        };
        // The link is published before the login process hands over its input.
        harness.login_ready.wait().await;
        for invalid in [CALLBACK_URL, "two words", ""] {
            let error = respond(invalid).await.unwrap_err();
            assert_eq!(
                error.detail,
                "Paste the code from the Antigravity page, or that page's full URL."
            );
        }
        let verifying = respond("4/0Ab-code").await.unwrap();
        assert_eq!(verifying.phase, ProviderAuthPhase::Verifying);
        assert_eq!(harness.login_code.wait().await, "4/0Ab-code");

        harness.authenticated.set(Ok(()));
        harness.discovered.set(Ok(()));
        harness.phase(ProviderAuthPhase::Succeeded).await;
        assert_eq!(
            harness.events.all(),
            [
                "login-open",
                "login-close",
                "process-open",
                "initialize",
                "authenticate",
                "session-new",
                "catalog-published",
                "process-close",
            ]
        );
    }

    #[tokio::test]
    async fn keeps_a_remote_flow_private_and_waits_for_native_auth_and_catalog_discovery() {
        let harness = harness(HarnessOptions::default());
        let flow_id = harness.start().await.flow_id.unwrap();
        let is_waiting = |state: &ProviderAuthState| state.phase == ProviderAuthPhase::Waiting;
        let waiting = harness.subscribed(OWNER, is_waiting).await;
        assert_eq!(
            waiting.authorization_url.as_deref(),
            Some(AUTHORIZATION_URL)
        );
        assert_eq!(waiting.credential_owner, Some("provider"));
        assert_eq!(
            waiting.interaction,
            Some(json!({
                "type": "browser",
                "id": flow_id,
                "url": AUTHORIZATION_URL,
                "requiresConsent": false,
                "acceptsCallback": true,
            }))
        );
        let other = harness.subscribed(OTHER_OWNER, is_waiting).await;
        assert_eq!(other.authorization_url, None);
        assert_eq!(other.flow_id, None);
        assert_eq!(other.interaction, Some(Value::Null));
        assert!(
            harness
                .complete(OTHER_OWNER, &flow_id, CALLBACK_URL)
                .await
                .is_err()
        );
        assert_eq!(harness.forwarded(), 0);

        let verifying = harness
            .complete(OWNER, &flow_id, CALLBACK_URL)
            .await
            .unwrap();
        assert_eq!(verifying.phase, ProviderAuthPhase::Verifying);
        assert_eq!(harness.forwarded(), 1);
        assert_eq!(harness.catalog(), PREVIOUS);

        harness.authenticated.set(Ok(()));
        harness.discovered.set(Ok(()));
        let succeeded = harness.phase(ProviderAuthPhase::Succeeded).await;
        assert_eq!(harness.catalog(), ["gemini-test"]);
        assert_eq!(succeeded.authorization_url, None);
        assert_eq!(succeeded.expires_at, None);
        assert_eq!(harness.events.all().last().unwrap(), "process-close");
    }

    #[tokio::test]
    async fn does_not_call_callback_http_success_a_successful_google_sign_in() {
        let harness = harness(HarnessOptions::default());
        let flow_id = harness.waiting().await;
        harness
            .complete(OWNER, &flow_id, CALLBACK_URL)
            .await
            .unwrap();
        harness
            .authenticated
            .set(Err(AntigravityAuthFailure::AcpRequest {
                code: -32603,
                error_message: format!("access_denied {CALLBACK_URL}"),
                method: None,
            }));
        let failed = harness.phase(ProviderAuthPhase::Failed).await;
        assert!(message(&failed).contains("not approved"));
        assert!(!message(&failed).contains("test-code"));
        assert_eq!(failed.authorization_url, None);
        assert_eq!(harness.catalog(), PREVIOUS);
        assert_eq!(harness.events.all().last().unwrap(), "process-close");
    }

    #[tokio::test]
    async fn rejects_mismatched_callbacks_without_sending_any_http_request() {
        let harness = harness(HarnessOptions::default());
        let flow_id = harness.waiting().await;
        for invalid in [
            CALLBACK_URL.replace("51234", "51235"),
            CALLBACK_URL.replace("test-state", "wrong-state"),
            CALLBACK_URL.replace("/?", "/other?"),
            format!("{CALLBACK_URL}&state=test-state"),
        ] {
            assert!(harness.complete(OWNER, &flow_id, &invalid).await.is_err());
        }
        assert_eq!(harness.forwarded(), 0);
        let waiting = harness.phase(ProviderAuthPhase::Waiting).await;
        assert_eq!(
            waiting.authorization_url.as_deref(),
            Some(AUTHORIZATION_URL)
        );
        harness.auth.cancel(OWNER, &flow_id).await.unwrap();
    }

    #[tokio::test]
    async fn fails_the_flow_when_delivery_fails_after_the_requesting_client_disconnects() {
        let gate = Deferred::<()>::new();
        let harness = harness(HarnessOptions {
            forward_callback: Some(Arc::new({
                let gate = gate.clone();
                move || {
                    let gate = gate.clone();
                    Box::pin(async move {
                        gate.wait().await;
                        Err(setup_failure("complete", "loopback refused"))
                    })
                }
            })),
            ..HarnessOptions::default()
        });
        let flow_id = harness.waiting().await;
        let request = tokio::spawn({
            let auth = harness.auth.clone();
            let input = ProviderAuthCompleteInput {
                flow_id,
                callback_url: CALLBACK_URL.to_owned(),
            };
            async move { auth.complete(OWNER, &input).await }
        });
        harness.phase(ProviderAuthPhase::Verifying).await;
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        gate.set(());
        let failed = harness.phase(ProviderAuthPhase::Failed).await;
        assert!(message(&failed).contains("Could not deliver"));
        harness.closed.wait().await;
    }

    #[tokio::test]
    async fn tells_the_requesting_client_that_delivery_failed() {
        let harness = harness(HarnessOptions {
            forward_callback: Some(Arc::new(|| {
                Box::pin(async { Err(setup_failure("complete", "loopback refused")) })
            })),
            ..HarnessOptions::default()
        });
        let flow_id = harness.waiting().await;
        let error = harness
            .complete(OWNER, &flow_id, CALLBACK_URL)
            .await
            .unwrap_err();
        assert_eq!(error, setup_failure("complete", FORWARDING_FAILED_MESSAGE));
    }

    #[tokio::test]
    async fn a_response_is_sent_once() {
        let harness = harness(HarnessOptions::default());
        let flow_id = harness.waiting().await;
        harness
            .complete(OWNER, &flow_id, CALLBACK_URL)
            .await
            .unwrap();
        let again = harness.complete(OWNER, &flow_id, CALLBACK_URL).await;
        assert_eq!(
            again.unwrap_err().detail,
            "The sign-in response was already sent. Wait for Google to finish."
        );
        assert_eq!(harness.forwarded(), 1);
    }

    #[tokio::test]
    async fn needs_the_link_before_a_response() {
        let harness = harness(not_interactive());
        let flow_id = harness.start().await.flow_id.unwrap();
        let error = harness.complete(OWNER, &flow_id, CALLBACK_URL).await;
        assert_eq!(
            error.unwrap_err().detail,
            "Wait for the Google sign-in link before you send a redirect URL."
        );
        let input = ProviderAuthRespondInput {
            flow_id: flow_id.clone(),
            interaction_id: flow_id,
            response: ProviderAuthResponse::Other,
        };
        assert_eq!(
            harness
                .auth
                .respond(OWNER, &input)
                .await
                .unwrap_err()
                .detail,
            "Wait for the Google sign-in link before you send a code."
        );
    }

    #[tokio::test]
    async fn cancel_closes_the_owned_process_without_forwarding_a_denial() {
        let harness = harness(HarnessOptions::default());
        let flow_id = harness.waiting().await;
        assert!(harness.auth.cancel(OTHER_OWNER, &flow_id).await.is_err());
        let cancelled = harness.auth.cancel(OWNER, &flow_id).await.unwrap();
        assert_eq!(cancelled.phase, ProviderAuthPhase::Cancelled);
        assert_eq!(cancelled.authorization_url, None);
        assert_eq!(harness.forwarded(), 0);
        assert_eq!(harness.events.all().last().unwrap(), "process-close");
        assert_eq!(harness.catalog(), PREVIOUS);
    }

    #[tokio::test]
    async fn a_sign_in_elsewhere_clears_a_failed_one() {
        let harness = harness(not_interactive());
        harness.start().await;
        harness.authenticate_called.wait().await;
        harness.auth.on_signed_in_elsewhere().await;
        assert_eq!(
            harness.auth.current_state(OWNER).phase,
            ProviderAuthPhase::Starting
        );
        harness.advance(300).await;
        harness.phase(ProviderAuthPhase::Failed).await;
        harness.auth.on_signed_in_elsewhere().await;
        let cleared = harness.phase(ProviderAuthPhase::Idle).await;
        assert_eq!(cleared.message, None);
    }

    #[tokio::test]
    async fn sign_out_closes_admission_and_every_process_before_fresh_native_logout() {
        let harness = harness(HarnessOptions::default());
        let (_, _lease) = harness
            .auth
            .with_process(chat_stop(&harness.events), async { Ok::<_, ()>(()) })
            .await
            .unwrap();
        let stop_sessions = Box::pin({
            let auth = harness.auth.clone();
            let events = harness.events.clone();
            async move {
                events.push("sessions-stop");
                let late = events.clone();
                let denied = auth
                    .with_process(idle_stop(), async move {
                        late.push("late-process");
                        Ok::<_, ()>(())
                    })
                    .await;
                assert!(denied.is_err());
                Ok(())
            }
        });
        let result = harness.auth.logout(stop_sessions).await.unwrap();
        assert_eq!(result.phase, ProviderAuthPhase::Idle);
        assert_eq!(
            harness.events.all(),
            [
                "sessions-stop",
                "chat-close",
                "process-open",
                "initialize",
                "logout",
                "catalog-cleared",
                "process-close",
            ]
        );
        assert!(harness.catalog().is_empty());
        assert!(
            harness
                .auth
                .with_process(idle_stop(), async { Ok::<_, ()>(()) })
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn sign_out_interrupts_startup() {
        let harness = harness(HarnessOptions::default());
        let entering = Deferred::<()>::new();
        let continue_startup = Deferred::<()>::new();
        let startup = tokio::spawn({
            let auth = harness.auth.clone();
            let events = harness.events.clone();
            let (entering, continue_startup) = (entering.clone(), continue_startup.clone());
            async move {
                auth.with_process(idle_stop(), async move {
                    entering.set(());
                    continue_startup.wait().await;
                    events.push("late-spawn");
                    Ok::<_, ()>(())
                })
                .await
                .is_err()
            }
        });
        entering.wait().await;
        harness.auth.logout(no_sessions()).await.unwrap();
        continue_startup.set(());
        assert!(startup.await.unwrap());
        let events = harness.events.all();
        assert!(!events.contains(&"late-spawn".to_owned()));
        assert!(events.contains(&"logout".to_owned()));
    }

    #[tokio::test]
    async fn failed_session_stopping_still_closes_owned_processes_and_skips_native_logout() {
        let harness = harness(HarnessOptions::default());
        let (_, _lease) = harness
            .auth
            .with_process(chat_stop(&harness.events), async { Ok::<_, ()>(()) })
            .await
            .unwrap();
        let failure = setup_failure("stopSessions", "Stop failed.");
        let stop_sessions = Box::pin({
            let failure = failure.clone();
            async move { Err(failure) }
        });
        assert_eq!(harness.auth.logout(stop_sessions).await, Err(failure));
        assert_eq!(harness.events.all(), ["chat-close"]);
        assert_eq!(harness.catalog(), PREVIOUS);
    }

    #[tokio::test]
    async fn finishes_sign_out_when_the_requesting_client_disconnects() {
        let harness = harness(HarnessOptions::default());
        let stopping = Deferred::<()>::new();
        let continue_stop = Deferred::<()>::new();
        let request = tokio::spawn({
            let auth = harness.auth.clone();
            let (stopping, continue_stop) = (stopping.clone(), continue_stop.clone());
            async move {
                auth.logout(Box::pin(async move {
                    stopping.set(());
                    continue_stop.wait().await;
                    Ok(())
                }))
                .await
            }
        });
        stopping.wait().await;
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        continue_stop.set(());
        let result = harness
            .subscribed(OWNER, |state| message(state) == "Signed out of Google.")
            .await;
        assert_eq!(result.phase, ProviderAuthPhase::Idle);
        assert!(harness.catalog().is_empty());
        assert!(harness.events.all().contains(&"logout".to_owned()));
    }

    #[tokio::test]
    async fn does_not_call_logout_unless_the_official_process_advertises_it() {
        let harness = harness(HarnessOptions {
            supports_logout: false,
            ..HarnessOptions::default()
        });
        let error = harness.auth.logout(no_sessions()).await.unwrap_err();
        assert_eq!(
            error.detail,
            "This Antigravity version does not support sign-out. Update the provider."
        );
        assert_eq!(
            harness.events.all(),
            ["process-open", "initialize", "process-close"]
        );
        assert_eq!(harness.catalog(), PREVIOUS);
        assert_eq!(
            message(&harness.auth.current_state(OWNER)),
            LOGOUT_FAILED_MESSAGE
        );
    }

    #[tokio::test]
    async fn sign_out_ends_a_running_sign_in_and_times_out() {
        let harness = harness(HarnessOptions {
            waits_for_ready: true,
            ..HarnessOptions::default()
        });
        harness.start().await;
        harness.initializing.wait().await;
        let logout = tokio::spawn({
            let auth = harness.auth.clone();
            async move { auth.logout(no_sessions()).await }
        });
        harness.closed.wait().await;
        // The fresh process never answers initialize either.
        harness.events.reach(5).await;
        harness.advance(90).await;
        let error = logout.await.unwrap().unwrap_err();
        assert_eq!(error.detail, "Antigravity sign-out timed out.");
        assert_eq!(
            harness.events.all(),
            [
                "process-open",
                "initialize",
                "process-close",
                "process-open",
                "initialize",
                "process-close",
            ]
        );
    }

    #[tokio::test]
    async fn closing_stops_the_flow_and_ends_every_subscription() {
        let harness = harness(HarnessOptions::default());
        harness.waiting().await;
        let states = harness.auth.subscribe(OWNER);
        harness.auth.close().await;
        assert_eq!(harness.events.all().last().unwrap(), "process-close");
        assert_eq!(states.collect::<Vec<_>>().await, []);
        assert!(harness.auth.start(OWNER, None).await.is_err());
        assert_eq!(
            harness.auth.logout(no_sessions()).await.unwrap_err().detail,
            "Antigravity setup is already stopping."
        );
    }

    #[test]
    fn recognizes_the_logout_prompt() {
        assert!(is_logout_prompt(" /logout\n", false));
        assert!(!is_logout_prompt("/logout", true));
        assert!(!is_logout_prompt("/logout now", false));
    }
}
