//! The texts that ortresd has Node's models write, for Git (`OrtresdStackedActions.ts`) and for
//! reviews (`OrtresdReviewGuides.ts`), and the server that a triage describes (`OrtresdTriage.ts`),
//! answered by ortresd itself on a server that runs without Node.

mod git_texts;
mod guides;
mod style;
mod threads;

use std::path::Path;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::CauseReason;
use ortres_shared::server_settings::ServerProvider;
use serde_json::{Map, Value, json};

pub use self::git_texts::{Templates, host_templates};
pub use self::threads::{StoredThreads, Threads};
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::git_stacked_pull_request::PULL_REQUEST_TEXT;
use crate::git_without_node::ReadSettings;
use crate::node_calls::AnswerHere;
use crate::text_generation::text_generation::TextGeneration;
use crate::without_node::server_log;

/// A failure is a defect to whoever asks.
type Answer = Result<Value, String>;

/// The models of the providers here, with the snapshots that the choice of a model reads.
pub struct Writer {
    pub texts: Arc<TextGeneration>,
    pub providers: Vec<ServerProvider>,
}

/// Waits for the providers. `None` when they cannot write yet.
pub type GetWriter = Arc<dyn Fn() -> BoxFuture<'static, Option<Writer>> + Send + Sync>;

pub struct Inputs {
    pub settings: ReadSettings,
    pub writer: GetWriter,
    pub threads: Arc<dyn Threads>,
    /// The Git executable, once it is known.
    pub git: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    pub definitions: Arc<SourceControlDefinitionRegistry>,
    pub templates: Templates,
    /// What [`triage_host`] gives.
    pub triage_host: Value,
}

struct Texts(Inputs);

impl Texts {
    async fn settings(&self) -> Option<Map<String, Value>> {
        (self.0.settings)().await?.as_object().cloned()
    }

    async fn writer(&self) -> Result<Writer, String> {
        let writer = (self.0.writer)().await;
        writer.ok_or_else(|| "No provider can write texts yet".to_owned())
    }
}

/// `TriageHost`. `deriveServerPaths` of config.ts names the files.
pub fn triage_host(base_dir: &Path, server_version: &str) -> Value {
    let path = |parts: &[&str]| {
        let path = (parts.iter()).fold(base_dir.to_owned(), |path, part| path.join(part));
        path.to_string_lossy().into_owned()
    };
    json!({
        "baseDir": path(&[]),
        "stateDir": path(&["userdata"]),
        "dbPath": path(&["userdata", "statev2.sqlite"]),
        "settingsPath": path(&["userdata", "settings.json"]),
        "logsDir": path(&["userdata", "logs"]),
        "serverLogPath": path(&["userdata", "logs", server_log::FILE_NAME]),
        "providerEventLogPath": path(&["userdata", "logs", "provider", "events.log"]),
        "terminalLogsDir": path(&["userdata", "logs", "terminals"]),
        "providerStatusCacheDir": path(&["caches"]),
        "secretsDir": path(&["userdata", "secrets"]),
        "serverVersion": server_version,
        "nodeVersion": "none, ortresd runs without it",
        "pid": std::process::id(),
    })
}

/// For [`crate::node_calls::NodeCalls::answer_here`].
pub fn answer_here(inputs: Inputs) -> AnswerHere {
    let texts = Arc::new(Texts(inputs));
    Box::new(move |tag, payload| {
        let (texts, input) = (Arc::clone(&texts), payload.clone());
        let answer: BoxFuture<'static, Answer> = match tag {
            "stackedActionCommitText" => async move { texts.commit(&input).await }.boxed(),
            PULL_REQUEST_TEXT => async move { texts.pull_request(&input).await }.boxed(),
            "reviewGuidePlan" => async move { texts.guide_plan(&input).await }.boxed(),
            "reviewGuidePullRequest" => {
                std::future::ready(Ok(guides::pull_request(&input))).boxed()
            }
            "reviewGuideWrite" => async move { texts.guide(input).await }.boxed(),
            "triageHost" => std::future::ready(Ok(texts.0.triage_host.clone())).boxed(),
            _ => return None,
        };
        let answer =
            answer.map(|answer| answer.map_err(|message| vec![CauseReason::Die(json!(message))]));
        Some(answer.boxed())
    })
}

fn text<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    let text = input[key].as_str();
    text.ok_or_else(|| format!("Expected {key}"))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests;
