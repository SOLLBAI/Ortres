//! `provider.consumeResetCredit` for a provider instance. Node runs the instances, so it names
//! the claim and refreshes the limits afterwards; the claim itself is made only here, by this
//! process's coordinator, also for a request Node answers
//! (`apps/server/src/ortresd/OrtresdResetCredits.ts`).

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use futures::future::FutureExt as _;
use ortres_protocol::{Failure, Router};
use ortres_provider::provider_core::server_provider_auth_flow::ProviderSetupError;
use ortres_provider::provider_core::server_snapshot_probe::ProbeCommands;
use ortres_shared::host_process;
use ortres_shared::js_text::js_trim;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::methods::{HandBack, hand_back_because, setup_failure};
use crate::node_calls::NodeCalls;
use crate::owned_tables::{now_iso, now_millis};
use crate::provider::claude_reset_credits::{
    ClaudeHttpClient, ReqwestClaudeHttpClient, consume_claude_reset_credit_with,
    is_settled_claude_reset_credit_failure,
};
use crate::provider::codex_provider::{
    CodexAppServerLaunch, CodexProviderServices, open_codex_app_server,
};
use crate::provider::drivers::codex_driver::consume_reset_credit;
use crate::reset_credit_coordinator::{
    ProviderConsumeResetCreditOutcome, ResetCreditCoordinator, make,
};

const INTERNAL_REDEEM: &str = "internal.providerResetCredit.redeem";
const PLAN: &str = "providerResetCreditPlan";
const CONFIRM: &str = "providerResetCreditConfirm";
const OPERATION: &str = "consume-reset-credit";
const PLAN_TIMEOUT: Duration = Duration::from_secs(10);
/// Past the reads of a slow usage probe, repeated while the limits are stale.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(240);
/// As `OrtresdUsageLimits.ts` says it for a hub's credit.
const UNANSWERED: &str = "The server did not say whether the credit was redeemed. Check your limits before you try again.";

/// What Node knows of one redemption (`ResetCreditClaim` in provider-core). Holds a Codex
/// environment, which can carry secrets: never logged or echoed.
#[derive(Deserialize)]
#[serde(
    tag = "driver",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Claim {
    ClaudeAgent {
        account_key: String,
        config_dir: PathBuf,
        account_config_path: PathBuf,
        version: String,
        grant_id: String,
    },
    Codex {
        account_key: String,
        binary_path: String,
        home_path: String,
        launch_args: String,
        environment: HashMap<String, String>,
    },
}

pub struct ResetCredits {
    node: Arc<NodeCalls>,
    coordinator: ResetCreditCoordinator,
    http: Arc<dyn ClaudeHttpClient>,
    platform: String,
    codex: CodexProviderServices,
    in_flight: Flights,
}

type Redeemed = Result<ProviderConsumeResetCreditOutcome, String>;

/// The claims on their way, by login and grant. The coordinator alone would send a second request
/// after the first, with a new key: a click repeated by a client that went away.
type Flight = (String, String);
type Flights = Mutex<HashMap<Flight, watch::Receiver<Option<Redeemed>>>>;

fn flights(
    flights: &Flights,
) -> MutexGuard<'_, HashMap<Flight, watch::Receiver<Option<Redeemed>>>> {
    flights.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Takes the claim off the list, also when it panics.
struct Landed<'a>(&'a Flights, Flight);

impl Drop for Landed<'_> {
    fn drop(&mut self) {
        flights(self.0).remove(&self.1);
    }
}

impl Claim {
    fn flight(&self) -> Flight {
        match self {
            Claim::ClaudeAgent {
                account_key,
                grant_id,
                ..
            } => (account_key.clone(), grant_id.clone()),
            Claim::Codex { account_key, .. } => (account_key.clone(), String::new()),
        }
    }
}

static HOST: OnceLock<Arc<ResetCredits>> = OnceLock::new();

fn codex_services() -> CodexProviderServices {
    CodexProviderServices {
        open_app_server: open_codex_app_server(),
        commands: ProbeCommands {
            // Only a probe runs one, and Node probes.
            spawn_and_collect: Arc::new(|_, _, _, _| {
                std::future::ready(Err("ortresd does not probe Codex".to_owned())).boxed()
            }),
            sleep: Arc::new(|duration| tokio::time::sleep(duration).boxed()),
        },
        home: host_process::home_directory(),
        now_ms: Arc::new(now_millis),
        now_iso: Arc::new(now_iso),
    }
}

pub fn serve(node: Arc<NodeCalls>) {
    HOST.get_or_init(|| {
        Arc::new(ResetCredits {
            node,
            coordinator: make(),
            http: Arc::new(ReqwestClaudeHttpClient),
            platform: host_process::platform().to_owned(),
            codex: codex_services(),
            in_flight: Flights::default(),
        })
    });
}

/// `ProviderConsumeResetCreditInput` in its instance form.
fn read_input(payload: &Value) -> Option<(String, Option<String>)> {
    let instance_id = crate::provider::provider_auth_rpc::read_instance(payload)?;
    let credit_id = match payload.get("creditId") {
        None => None,
        Some(credit_id) => {
            let trimmed = js_trim(credit_id.as_str()?);
            Some((!trimmed.is_empty()).then(|| trimmed.to_owned())?)
        }
    };
    Some((instance_id, credit_id))
}

pub fn is_valid_input(payload: &Value) -> bool {
    read_input(payload).is_some()
}

fn refused(instance_id: &str, detail: &str) -> Failure {
    setup_failure(&ProviderSetupError {
        instance_id: instance_id.to_owned(),
        operation: OPERATION.to_owned(),
        detail: detail.to_owned(),
        cause: None,
    })
}

impl ResetCredits {
    /// Sends the claim, or waits for the same one already on its way. The error is what the
    /// client reads.
    async fn redeem(&self, claim: &Claim) -> Redeemed {
        let key = claim.flight();
        let joined = match flights(&self.in_flight).entry(key.clone()) {
            Entry::Occupied(flight) => Err(flight.get().clone()),
            Entry::Vacant(free) => {
                let (landing, flight) = watch::channel(None);
                free.insert(flight);
                Ok(landing)
            }
        };
        match joined {
            Err(mut flight) => {
                let landed = flight.wait_for(Option::is_some).await.ok();
                landed
                    .and_then(|outcome| outcome.clone())
                    .unwrap_or_else(|| Err(UNANSWERED.to_owned()))
            }
            Ok(landing) => {
                let _landed = Landed(&self.in_flight, key);
                let outcome = self.send(claim).await;
                landing.send_replace(Some(outcome.clone()));
                outcome
            }
        }
    }

    async fn send(&self, claim: &Claim) -> Redeemed {
        match claim {
            Claim::ClaudeAgent {
                account_key,
                config_dir,
                account_config_path,
                version,
                grant_id,
            } => self
                .coordinator
                .redeem(
                    account_key,
                    |request_id| async move {
                        consume_claude_reset_credit_with(
                            config_dir,
                            account_config_path,
                            version,
                            grant_id,
                            &request_id,
                            &self.platform,
                            self.http.as_ref(),
                        )
                        .await
                    },
                    Some(&is_settled_claude_reset_credit_failure),
                )
                .await
                .map_err(|error| {
                    let message = error.message();
                    // Not the cause: a decoding error can quote the login file.
                    tracing::warn!("Claude reset credit claim failed: {message}");
                    message
                }),
            Claim::Codex {
                account_key,
                binary_path,
                home_path,
                launch_args,
                environment,
            } => {
                let launch = CodexAppServerLaunch {
                    binary_path: binary_path.clone(),
                    home_path: home_path.clone(),
                    launch_args: launch_args.clone(),
                    environment: environment.clone(),
                };
                self.coordinator
                    .redeem(
                        account_key,
                        |key| consume_reset_credit(&self.codex, &launch, key),
                        None,
                    )
                    .await
                    .map_err(|reason| {
                        tracing::warn!("Codex reset credit claim failed: {reason}");
                        "Codex could not redeem the reset credit.".to_owned()
                    })
            }
        }
    }

    /// The claim and Node's refresh of the limits. Runs on a task of its own, so a client that
    /// goes away does not cut a claim that is on its way.
    async fn redeem_and_confirm(
        &self,
        instance_id: &str,
        claim: Option<Claim>,
    ) -> Result<Value, Failure> {
        let (outcome, name) = match &claim {
            None => (ProviderConsumeResetCreditOutcome::NoCredit, "Claude"),
            Some(claim) => {
                let name = match claim {
                    Claim::ClaudeAgent { .. } => "Claude",
                    Claim::Codex { .. } => "Codex",
                };
                let outcome = self.redeem(claim).await;
                (
                    outcome.map_err(|detail| refused(instance_id, &detail))?,
                    name,
                )
            }
        };
        let payload = json!({ "instanceId": instance_id, "outcome": outcome.as_str() });
        let confirmed = self.node.call(CONFIRM, payload, CONFIRM_TIMEOUT).await;
        let detail = match confirmed {
            Ok(answer) => answer["refused"]["detail"].as_str().map(str::to_owned),
            Err(_) => (outcome == ProviderConsumeResetCreditOutcome::Reset).then(|| {
                format!(
                    "The reset was applied, but {name} could not confirm the new limits. Refresh to check."
                )
            }),
        };
        match detail {
            Some(detail) => Err(refused(instance_id, &detail)),
            None => Ok(json!({ "outcome": outcome.as_str() })),
        }
    }

    /// Hands back only while nothing has been sent.
    async fn answer(self: Arc<Self>, payload: &Value) -> Result<Value, Failure> {
        let unsupported = || hand_back_because(HandBack::Unsupported);
        let (instance_id, credit_id) = read_input(payload).ok_or_else(unsupported)?;
        let mut request = json!({ "instanceId": instance_id });
        if let Some(credit_id) = credit_id {
            request["creditId"] = json!(credit_id);
        }
        let plan = self.node.call(PLAN, request, PLAN_TIMEOUT).await;
        let plan = plan.map_err(|_| unsupported())?;
        if let Some(detail) = plan["refused"]["detail"].as_str() {
            return Err(refused(&instance_id, detail));
        }
        let claim = plan.get("claim").ok_or_else(unsupported)?;
        let claim = serde_json::from_value::<Option<Claim>>(claim.clone());
        let claim = claim.map_err(|_| unsupported())?;
        outlive(instance_id.clone(), async move {
            self.redeem_and_confirm(&instance_id, claim).await
        })
        .await
    }

    /// Node's own redemption, for a request it answers.
    async fn answer_node(self: Arc<Self>, payload: &Value) -> Result<Value, Failure> {
        let invalid = || Failure::Die(json!("Invalid reset credit claim"));
        let instance_id = payload["instanceId"].as_str().ok_or_else(invalid)?;
        let instance_id = instance_id.to_owned();
        let claim = serde_json::from_value::<Claim>(payload["claim"].clone());
        let claim = claim.map_err(|_| invalid())?;
        outlive(instance_id.clone(), async move {
            let outcome = self.redeem(&claim).await;
            let outcome = outcome.map_err(|detail| refused(&instance_id, &detail))?;
            Ok(json!({ "outcome": outcome.as_str() }))
        })
        .await
    }
}

async fn outlive(
    instance_id: String,
    work: impl Future<Output = Result<Value, Failure>> + Send + 'static,
) -> Result<Value, Failure> {
    let done = tokio::spawn(work).await;
    done.unwrap_or_else(|_| Err(refused(&instance_id, UNANSWERED)))
}

/// Answers a client, whose scope the caller has checked.
pub async fn consume_here(payload: &Value) -> Result<Value, Failure> {
    let host = HOST.get().cloned();
    let host = host.ok_or_else(|| hand_back_because(HandBack::Unsupported))?;
    host.answer(payload).await
}

pub fn internal_routes(router: Router) -> Router {
    router.unary(INTERNAL_REDEEM, |payload, _| {
        async move {
            let host = HOST.get().cloned();
            let host = host.ok_or_else(|| Failure::Die(json!("Reset credits are not served")))?;
            host.answer_node(&payload).await
        }
        .boxed()
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "provider_reset_credit_tests.rs"]
mod tests;
