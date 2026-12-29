//! What ortresd asks of Node about pull requests and their hosts, answered by ortresd itself on a
//! server that runs without Node.

mod app_sign_in;
mod pull_requests;

use std::collections::HashMap;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::CauseReason;
use ortres_shared::host_process;
use serde_json::{Value, json};

use self::app_sign_in::AppSignIn;
pub use self::app_sign_in::UpdateSettings;
use self::pull_requests::PullRequests;
pub use self::pull_requests::not_read;
use crate::git_without_node::ReadSettings;
use crate::node_calls::AnswerHere;
use crate::orchestrator_runtime::run::made_services;
use crate::os_jank::{RefreshPathServices, refresh_path_from_login_shell};
use crate::pull_request::pull_request_service::live::refreshes::REFRESHES;
use crate::source_control::source_control_definitions::source_control_definitions;
use crate::without_node::feeds;

/// A failure is a defect to whoever asks.
type Answer = Result<Value, String>;

pub struct Inputs {
    pub settings: ReadSettings,
    pub update_settings: UpdateSettings,
}

/// The reference as the pull requests of this server spell it.
fn canonical_here(reference: Value) -> BoxFuture<'static, Option<Value>> {
    async move { made_services()?.pull_requests.canonical(&reference).await }.boxed()
}

/// What Node's `process.env` holds after `refreshPathFromLoginShell`. The caller keeps only the
/// names that a login shell repairs.
async fn refresh_path() -> Answer {
    let mut environment: HashMap<String, String> = host_process::environment()
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
        .collect();
    refresh_path_from_login_shell(&mut environment, &RefreshPathServices::live()).await;
    environment.retain(|_, value| !value.is_empty());
    Ok(json!(environment))
}

/// For [`crate::node_calls::NodeCalls::answer_here`].
pub fn answer_here(inputs: Inputs) -> Result<AnswerHere, String> {
    let definitions = source_control_definitions()?;
    let pull_requests = PullRequests::new(
        definitions,
        Arc::new(canonical_here),
        Arc::new(|revision| {
            REFRESHES.raise_to(revision);
        }),
    );
    let app_sign_in = AppSignIn::of_this_server(inputs.settings, inputs.update_settings);
    Ok(answers_of(pull_requests, app_sign_in))
}

fn answers_of(pull_requests: Arc<PullRequests>, app_sign_in: Arc<AppSignIn>) -> AnswerHere {
    let told = Arc::clone(&pull_requests);
    let feeds = feeds::answer_here(Box::new(move |feed| told.feed(feed["topic"].as_str()?)));
    Box::new(move |tag, payload| {
        let answer = (pull_requests.answer(tag, payload))
            .or_else(|| app_sign_in.answer(tag, payload))
            .or_else(|| {
                Some(match tag {
                    "sourceControlRefreshPath" => refresh_path().boxed(),
                    // The registry whose rescan is told of is the only one, and the index of the
                    // workspace entries follows its folders by itself.
                    "sourceControlRescanned" | "refreshWorkspaceEntries" => {
                        std::future::ready(Ok(Value::Null)).boxed()
                    }
                    _ => return None,
                })
            });
        let Some(answer) = answer else {
            return feeds(tag, payload);
        };
        let answer =
            answer.map(|answer| answer.map_err(|message| vec![CauseReason::Die(json!(message))]));
        Some(answer.boxed())
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
