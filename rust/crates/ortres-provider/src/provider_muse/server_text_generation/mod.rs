#![allow(dead_code)]

//! Port of `packages/provider-muse/src/server/textGeneration.ts`. The SDK connection has no Rust
//! port, so the host comes from the adapter's [`CreateMuseHostFn`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use crate::muse::{muse_model_capabilities, resolve_muse_reasoning_effort};
use crate::provider_core::server_text_generation_operations::{
    BranchNames, CommitMessageGenerationResult, Operation, PrContentGenerationResult,
    TranscriptionPostProcessingOutput, decode_json_reply, generated_thread_title,
    investigation_unsupported,
};
use crate::provider_core::server_text_generation_prompts::prompt_from_message_input::{
    ThreadTitlePromptInput, build_branch_name_prompt, build_thread_title_prompt,
};
use crate::provider_core::server_text_generation_prompts::{
    BranchNamePromptInput, CommitMessagePromptInput, PrContentPromptInput,
    build_commit_message_prompt, build_pr_content_prompt,
};
use crate::provider_core::server_text_generation_utils::{
    TextGenerationError, sanitize_commit_subject, sanitize_pr_title,
};
use crate::provider_muse::server_adapter::tools_with_native_rows::MUSE_DEFAULT_MODEL;
use crate::provider_muse::server_adapter::{
    CreateMuseHostFn, MuseCommandOptions, MuseHost, MuseModelCatalogFn, MuseSettings,
};
use crate::provider_muse::server_usage_limits::is_muse_usage_limit_failure;
use crate::provider_options::{ModelSelection, get_model_selection_string_option_value};
use crate::server_sdk::MuseSdkHostOptions;
use ortres_shared::server_settings::DEFAULT_TEXT_GENERATION_REASONING_EFFORT;

const TIMEOUT: Duration = Duration::from_secs(180);

/// `Schema.optionalKey`: the key may be missing but not `null`.
fn optional_key<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct SessionStarted {
    session: StartedSession,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartedSession {
    session_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemNotification {
    session_id: String,
    item: NotifiedItem,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NotifiedItem {
    item_id: String,
    kind: String,
    revision: i64,
    #[serde(default, deserialize_with = "optional_key")]
    turn_id: Option<String>,
    #[serde(default, deserialize_with = "optional_key")]
    text: Option<String>,
    #[serde(default, deserialize_with = "optional_key")]
    retracted: Option<bool>,
    #[serde(default, deserialize_with = "optional_key")]
    truncated: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct TurnError {
    #[serde(default, deserialize_with = "optional_key")]
    kind: Option<String>,
    message: String,
    #[serde(default, deserialize_with = "optional_key")]
    quota: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TurnCompleted {
    session_id: String,
    turn_id: String,
    terminal: String,
    #[serde(default, deserialize_with = "optional_key")]
    reason: Option<String>,
    #[serde(default, deserialize_with = "optional_key")]
    error: Option<TurnError>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApprovalRequested {
    session_id: String,
    approval_id: String,
    current_requirement_id: Value,
    available_choices: Vec<ApprovalChoice>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApprovalChoice {
    choice_id: String,
    decision: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserInputRequested {
    session_id: String,
    user_input_id: String,
}

fn decode<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T, GenerateFailure> {
    serde_json::from_value(value).map_err(|error| GenerateFailure::Error(error.to_string()))
}

/// The cause of the `MuseSdkError` generation fails with.
#[derive(Debug)]
enum GenerateFailure {
    /// `MuseTurnFailure`.
    Turn(TurnError),
    Error(String),
}

impl GenerateFailure {
    fn new(message: &str) -> Self {
        Self::Error(message.to_owned())
    }

    fn into_message(self) -> String {
        match self {
            Self::Turn(error) => error.message,
            Self::Error(message) => message,
        }
    }
}

/// `museFailureDetail`.
fn muse_failure_detail(cause: &GenerateFailure) -> &'static str {
    let error = match cause {
        GenerateFailure::Turn(error) => Some(error),
        GenerateFailure::Error(_) => None,
    };
    // Muse sends `quota` only for quota exhaustion, which it still labels `modelError`.
    if error.is_some_and(|error| error.quota.is_some())
        || is_muse_usage_limit_failure(error.map(|error| error.message.as_str()))
    {
        return "Muse Code usage limit reached. Try again after it resets.";
    }
    match error.and_then(|error| error.kind.as_deref()) {
        Some("authRequired") => {
            "Muse Code is not signed in. Run `muse login` on this Ortres server host."
        }
        Some("modelError") => {
            "Muse Code's model request failed. Try again or choose another Muse model."
        }
        _ => {
            "Muse Code text generation failed. Check Muse login and availability on this Ortres server host."
        }
    }
}

type Completion = Result<String, GenerateFailure>;

/// What the notification handlers of `generateMuseText` share.
struct Generation {
    turn_id: String,
    session_id: Mutex<Option<String>>,
    /// In order of first arrival, as in a JS `Map`.
    messages: Mutex<Vec<NotifiedItem>>,
    completion: Mutex<Option<oneshot::Sender<Completion>>>,
}

impl Generation {
    /// The first settlement wins.
    fn settle(&self, result: Completion) {
        let sender = self
            .completion
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(sender) = sender {
            let _ = sender.send(result);
        }
    }

    fn is_session(&self, session_id: &str) -> bool {
        self.session_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_deref()
            == Some(session_id)
    }

    /// `rejectInteractive`: the command that declines the request, if it is for this session.
    fn reject_interactive(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Option<(&'static str, Value)>, GenerateFailure> {
        let interactive =
            || GenerateFailure::new("Muse requested an interactive action during text generation.");
        if method == "approval/requested" {
            let approval: ApprovalRequested = decode(params)?;
            if !self.is_session(&approval.session_id) {
                return Ok(None);
            }
            self.settle(Err(interactive()));
            let deny = approval
                .available_choices
                .iter()
                .find(|choice| choice.decision == "denied");
            Ok(deny.map(|deny| {
                (
                    "approval/decide",
                    json!({
                        "sessionId": approval.session_id,
                        "approvalId": approval.approval_id,
                        "requirementId": approval.current_requirement_id,
                        "choiceId": deny.choice_id,
                    }),
                )
            }))
        } else {
            let request: UserInputRequested = decode(params)?;
            if !self.is_session(&request.session_id) {
                return Ok(None);
            }
            self.settle(Err(interactive()));
            Ok(Some((
                "userInput/cancel",
                json!({
                    "sessionId": request.session_id,
                    "userInputId": request.user_input_id,
                    "reason": "Ortres text generation cannot request user input.",
                }),
            )))
        }
    }

    fn item_changed(&self, params: Value) -> Result<(), GenerateFailure> {
        let ItemNotification { session_id, item } = decode(params)?;
        if !self.is_session(&session_id)
            || item.turn_id.as_deref() != Some(self.turn_id.as_str())
            || item.kind != "agentMessage"
        {
            return Ok(());
        }
        let mut messages = self.messages.lock().unwrap_or_else(PoisonError::into_inner);
        match messages
            .iter_mut()
            .find(|previous| previous.item_id == item.item_id)
        {
            Some(previous) if item.revision > previous.revision => *previous = item,
            Some(_) => {}
            None => messages.push(item),
        }
        Ok(())
    }

    fn turn_completed(&self, params: Value) -> Result<(), GenerateFailure> {
        let completed: TurnCompleted = decode(params)?;
        if !self.is_session(&completed.session_id) || completed.turn_id != self.turn_id {
            return Ok(());
        }
        if completed.terminal != "completed" {
            let error = completed.error.or_else(|| {
                completed.reason.map(|message| TurnError {
                    kind: None,
                    message,
                    quota: None,
                })
            });
            return Err(match error {
                Some(error) => GenerateFailure::Turn(error),
                None => GenerateFailure::Error(format!("Muse turn {}.", completed.terminal)),
            });
        }
        let messages = self.messages.lock().unwrap_or_else(PoisonError::into_inner);
        // A turn may include commentary before its final structured answer.
        let answer = messages.iter().rfind(|item| item.retracted != Some(true));
        if answer.is_some_and(|answer| answer.truncated == Some(true)) {
            return Err(GenerateFailure::new(
                "Muse text generation returned a truncated response.",
            ));
        }
        self.settle(Ok(answer
            .and_then(|answer| answer.text.clone())
            .unwrap_or_default()));
        Ok(())
    }
}

/// `generateMuseText`. Dropping the future is the abort signal.
async fn generate_muse_text(
    host: &Arc<dyn MuseHost>,
    workspace_root: &str,
    prompt: &str,
    model_id: Option<&str>,
    reasoning_effort: Option<&str>,
) -> Completion {
    let (sender, mut completion) = oneshot::channel();
    let generation = Arc::new(Generation {
        turn_id: host.mint_command_id(),
        session_id: Mutex::new(None),
        messages: Mutex::new(Vec::new()),
        completion: Mutex::new(Some(sender)),
    });

    let state = Arc::clone(&generation);
    // The host owns this handler, so a strong reference would keep it alive forever.
    let weak_host = Arc::downgrade(host);
    let runtime = tokio::runtime::Handle::current();
    host.on_notification(Box::new(move |method, params| {
        let handled = match method.as_str() {
            "item/completed" | "item/updated" => state.item_changed(params),
            "turn/completed" => state.turn_completed(params),
            "approval/requested" | "userInput/requested" => {
                state.reject_interactive(&method, params).map(|command| {
                    if let (Some((method, params)), Some(host)) = (command, weak_host.upgrade()) {
                        runtime.spawn(host.command(method, params, MuseCommandOptions::default()));
                    }
                })
            }
            "view/gap" => Err(GenerateFailure::new(
                "Muse text generation lost part of its response.",
            )),
            _ => Ok(()),
        };
        if let Err(error) = handled {
            state.settle(Err(error));
        }
    }));
    let state = Arc::clone(&generation);
    host.on_protocol_error(Box::new(move |message| {
        state.settle(Err(GenerateFailure::Error(message)));
    }));
    let state = Arc::clone(&generation);
    host.on_server_request(Box::new(move |_| {
        let error = "Ortres text generation cannot approve interactive requests.";
        state.settle(Err(GenerateFailure::new(error)));
        Err(error.to_owned())
    }));
    let mut closed = host.closed();
    let mut exited = host.exited();

    let mut params = Map::new();
    params.insert("workspaceRoot".to_owned(), json!(workspace_root));
    params.insert("providerId".to_owned(), json!("meta"));
    if let Some(model_id) = model_id.filter(|model_id| !model_id.is_empty()) {
        params.insert("modelId".to_owned(), json!(model_id));
    }
    params.insert("approvalMode".to_owned(), json!("denyUnmatched"));
    let started = host
        .command(
            "session/start",
            Value::Object(params),
            MuseCommandOptions::default(),
        )
        .await
        .map_err(|error| GenerateFailure::Error(error.message))?;
    let session_id = decode::<SessionStarted>(started)?.session.session_id;
    *generation
        .session_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(session_id.clone());

    let mut params = Map::new();
    params.insert("sessionId".to_owned(), json!(session_id));
    params.insert(
        "input".to_owned(),
        json!([{ "type": "text", "text": prompt }]),
    );
    if let Some(reasoning_effort) = reasoning_effort {
        params.insert("reasoningEffort".to_owned(), json!(reasoning_effort));
    }
    let mut acknowledgement = host.command(
        "turn/start",
        Value::Object(params),
        MuseCommandOptions {
            command_id: Some(generation.turn_id.clone()),
            ..MuseCommandOptions::default()
        },
    );
    let mut acknowledged = false;
    // Notifications may settle the turn before the turn/start acknowledgement arrives.
    loop {
        tokio::select! {
            biased;
            Ok(result) = &mut completion => return result,
            () = &mut closed => return Err(GenerateFailure::new(
                "Muse connection closed before text generation completed.",
            )),
            _ = &mut exited => return Err(GenerateFailure::new(
                "Muse exited before text generation completed.",
            )),
            answer = &mut acknowledgement, if !acknowledged => {
                answer.map_err(|error| GenerateFailure::Error(error.message))?;
                acknowledged = true;
            }
        }
    }
}

/// `makeTempDirectoryScoped({ prefix: "ortres-muse-text-" })`.
fn make_temp_directory() -> std::io::Result<PathBuf> {
    let path = std::env::temp_dir().join(format!("ortres-muse-text-{}", uuid::Uuid::new_v4()));
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&path)?;
    Ok(path)
}

/// The scope of one request: closes the host, then removes its folder. Dropping it unreleased
/// (the caller was interrupted) does the same in the background.
struct RequestScope {
    directory: Option<PathBuf>,
    host: Option<Arc<dyn MuseHost>>,
}

impl RequestScope {
    fn close(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let directory = self.directory.take()?;
        let host = self.host.take();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            let _ = std::fs::remove_dir_all(directory);
            return None;
        };
        Some(runtime.spawn(async move {
            if let Some(host) = host {
                let _ = host.close().await;
            }
            let _ = tokio::fs::remove_dir_all(directory).await;
        }))
    }
}

impl Drop for RequestScope {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// The options of `makeMuseTextGeneration`.
#[derive(Clone)]
pub struct MuseTextGenerationOptions {
    pub environment: Option<HashMap<String, String>>,
    pub model_catalog: Option<MuseModelCatalogFn>,
    /// Required: there is no Rust port of the SDK to default to.
    pub create_host: CreateMuseHostFn,
    /// `sanitizeBranchFragment` and `sanitizeFeatureBranchName`, which have no Rust port yet.
    pub branch_names: Arc<dyn BranchNames>,
}

/// The `ProviderTextGeneration` that `makeMuseTextGeneration` returns.
pub struct MuseTextGeneration {
    settings: MuseSettings,
    options: MuseTextGenerationOptions,
}

/// `makeMuseTextGeneration`.
pub fn make_muse_text_generation(
    settings: MuseSettings,
    options: MuseTextGenerationOptions,
) -> MuseTextGeneration {
    MuseTextGeneration { settings, options }
}

fn text<'a>(generated: &'a Value, key: &str) -> &'a str {
    generated
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn js_trim(value: &str) -> &str {
    // JS trims U+FEFF, and does not trim U+0085.
    value.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}

impl MuseTextGeneration {
    fn host_options(&self, cwd: &Path) -> MuseSdkHostOptions {
        MuseSdkHostOptions {
            binary_path: self.settings.binary_path.clone(),
            cwd: Some(cwd.to_string_lossy().into_owned()),
            environment: self.options.environment.clone(),
            read_only: Some(true),
            // Muse derives SDK turn events from its session log, including completion.
            session_logging: Some(true),
            ..MuseSdkHostOptions::default()
        }
    }

    async fn respond(
        &self,
        scope: &mut RequestScope,
        prompt: &str,
        model_id: Option<&str>,
        reasoning_effort: Option<&str>,
    ) -> Completion {
        // Metadata requests already include their context and do not need checkout configuration.
        let cwd =
            make_temp_directory().map_err(|error| GenerateFailure::Error(error.to_string()))?;
        scope.directory = Some(cwd.clone());
        let options = self.host_options(&cwd);
        let host = (self.options.create_host)(options, Arc::new(|_| {}))
            .await
            .map_err(|error| GenerateFailure::Error(error.cause))?;
        scope.host = Some(Arc::clone(&host));
        generate_muse_text(
            &host,
            &cwd.to_string_lossy(),
            prompt,
            model_id,
            reasoning_effort,
        )
        .await
    }

    /// `runMuseJson`; `built` is a prompt builder's `{ prompt, outputSchema }`.
    async fn run_muse_json(
        &self,
        operation: Operation,
        built: Value,
        model_selection: &ModelSelection,
    ) -> Result<Value, TextGenerationError> {
        let failed = |detail: &str, cause: Option<String>| TextGenerationError {
            operation: operation.as_str().to_owned(),
            detail: detail.to_owned(),
            cause,
        };
        if !self.settings.enabled {
            return Err(failed("Muse Code is disabled.", None));
        }
        let selected_model = Some(js_trim(&model_selection.model))
            .filter(|model| !model.is_empty() && *model != MUSE_DEFAULT_MODEL);
        let models = match &self.options.model_catalog {
            Some(catalog) => catalog().await,
            None => Vec::new(),
        };
        let flag = |model: &Value, key: &str| model.get(key) == Some(&Value::Bool(true));
        let catalog_model = models.iter().find(|model| match selected_model {
            Some(selected) => model.get("slug").and_then(Value::as_str) == Some(selected),
            None => flag(model, "isDefault") && !flag(model, "isCustom"),
        });
        let model_id =
            selected_model.or_else(|| catalog_model.and_then(|model| model.get("slug")?.as_str()));
        let capabilities = catalog_model
            .and_then(|model| model.get("capabilities"))
            .filter(|capabilities| !capabilities.is_null())
            .cloned()
            .unwrap_or_else(|| muse_model_capabilities(None));
        let saved_effort =
            get_model_selection_string_option_value(Some(model_selection), "reasoningEffort");
        let reasoning_effort = resolve_muse_reasoning_effort(
            Some(&capabilities),
            Some(
                saved_effort
                    .as_deref()
                    .unwrap_or(DEFAULT_TEXT_GENERATION_REASONING_EFFORT),
            ),
        );
        let output_schema = built.get("outputSchema").cloned().unwrap_or_default();
        let json_schema = serde_json::to_string(&output_schema)
            .map_err(|error| failed("Invalid output schema.", Some(error.to_string())))?;
        let prompt = format!(
            "{}\n\nReturn only a JSON object matching this schema, with no markdown fences. Do not use tools or ask questions.\n{json_schema}",
            text(&built, "prompt"),
        );

        let mut scope = RequestScope {
            directory: None,
            host: None,
        };
        let response = tokio::time::timeout(
            TIMEOUT,
            self.respond(&mut scope, &prompt, model_id, reasoning_effort.as_deref()),
        )
        .await;
        if let Some(closing) = scope.close() {
            let _ = closing.await;
        }
        let response = response
            .map_err(|_| failed("Muse request timed out.", None))?
            // The cause keeps Muse's own words, which the detail must not repeat.
            .map_err(|cause| failed(muse_failure_detail(&cause), Some(cause.into_message())))?;
        decode_json_reply(operation, &output_schema, "Muse", &response)
    }

    pub async fn generate_commit_message(
        &self,
        model_selection: &ModelSelection,
        input: CommitMessagePromptInput,
    ) -> Result<CommitMessageGenerationResult, TextGenerationError> {
        let built = build_commit_message_prompt(input);
        let generated = self
            .run_muse_json(Operation::GenerateCommitMessage, built, model_selection)
            .await?;
        let branch_names = &self.options.branch_names;
        Ok(CommitMessageGenerationResult {
            subject: sanitize_commit_subject(text(&generated, "subject")),
            body: js_trim(text(&generated, "body")).to_owned(),
            branch: generated
                .get("branch")
                .and_then(Value::as_str)
                .map(|branch| branch_names.sanitize_feature_branch_name(branch)),
        })
    }

    pub async fn generate_pr_content(
        &self,
        model_selection: &ModelSelection,
        input: PrContentPromptInput,
    ) -> Result<PrContentGenerationResult, TextGenerationError> {
        let built = build_pr_content_prompt(input);
        let generated = self
            .run_muse_json(Operation::GeneratePrContent, built, model_selection)
            .await?;
        Ok(PrContentGenerationResult {
            title: sanitize_pr_title(text(&generated, "title")),
            body: js_trim(text(&generated, "body")).to_owned(),
        })
    }

    /// Resolves to the branch name.
    pub async fn generate_branch_name(
        &self,
        model_selection: &ModelSelection,
        input: &BranchNamePromptInput,
    ) -> Result<String, TextGenerationError> {
        let built = build_branch_name_prompt(input);
        let generated = self
            .run_muse_json(Operation::GenerateBranchName, built, model_selection)
            .await?;
        // Without naming options this is `sanitizeBranchFragment`.
        Ok(self
            .options
            .branch_names
            .format_generated_branch_name(text(&generated, "branch"), None))
    }

    /// Resolves to the title.
    pub async fn generate_thread_title(
        &self,
        model_selection: &ModelSelection,
        input: &ThreadTitlePromptInput,
    ) -> Result<String, TextGenerationError> {
        let built = build_thread_title_prompt(input);
        let generated = self
            .run_muse_json(Operation::GenerateThreadTitle, built, model_selection)
            .await?;
        generated_thread_title(text(&generated, "title"))
    }

    pub async fn generate_transcription_post_processing(
        &self,
        model_selection: &ModelSelection,
        prompt: &str,
    ) -> Result<TranscriptionPostProcessingOutput, TextGenerationError> {
        let built = json!({
            "prompt": prompt,
            "outputSchema": {
                "type": "object",
                "properties": { "transcription": { "type": "string" } },
                "required": ["transcription"],
                "additionalProperties": false,
            },
        });
        let generated = self
            .run_muse_json(
                Operation::GenerateTranscriptionPostProcessing,
                built,
                model_selection,
            )
            .await?;
        Ok(TranscriptionPostProcessingOutput {
            transcription: text(&generated, "transcription").to_owned(),
        })
    }

    /// Muse cannot be held to read-only access, so this always fails.
    pub fn generate_review_guide(&self) -> Result<Value, TextGenerationError> {
        let operation = Operation::GenerateReviewGuide.as_str();
        Err(investigation_unsupported(operation, "Muse Code"))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::future::BoxFuture;
    use pretty_assertions::assert_eq;
    use tokio::sync::watch;

    use super::*;
    use crate::provider_muse::server_adapter::{
        MuseNotificationHandler, MuseProcessExit, MuseProtocolErrorHandler, MuseRpcFuture,
        MuseServerRequestHandler,
    };
    use crate::provider_options::{OptionValue, ProviderOptionSelection};

    const MODEL: &str = "muse-spark-1.3-contributor";
    const CWD: &str = "/project/should-not-be-used";
    /// Only bounds a hanging test.
    const HANG: Duration = Duration::from_secs(20);

    struct PlainBranchNames;
    impl BranchNames for PlainBranchNames {
        fn format_generated_branch_name(&self, raw: &str, _naming: Option<&Value>) -> String {
            raw.to_owned()
        }
        fn sanitize_feature_branch_name(&self, raw: &str) -> String {
            format!("feature/{raw}")
        }
    }

    type OnTurn = Box<dyn Fn(&FakeHost) + Send + Sync>;

    struct FakeHost {
        handler: Mutex<Option<MuseNotificationHandler>>,
        sequence: Mutex<u64>,
        active_turn_id: Mutex<Option<String>>,
        calls: Mutex<Vec<(String, Value, Option<String>)>>,
        on_turn: Option<OnTurn>,
        acknowledge_turn: bool,
        started: watch::Sender<bool>,
        connection_closed: watch::Sender<bool>,
        close_count: watch::Sender<usize>,
    }

    impl FakeHost {
        fn emit(&self, method: &str, params: Value) {
            let turn_id = json!(*self.active_turn_id.lock().unwrap());
            let mut full = json!({ "sessionId": "session-1", "turnId": turn_id });
            for (key, value) in params.as_object().unwrap() {
                if key == "item" {
                    let mut item = json!({ "revision": 1, "turnId": turn_id });
                    for (key, value) in value.as_object().unwrap() {
                        item[key] = value.clone();
                    }
                    full["item"] = item;
                } else {
                    full[key] = value.clone();
                }
            }
            self.handler.lock().unwrap().as_ref().unwrap()(method.to_owned(), full);
        }

        fn call(&self, method: &str) -> (Value, Option<String>) {
            let calls = self.calls.lock().unwrap();
            let (_, params, id) = calls.iter().find(|call| call.0 == method).unwrap();
            (params.clone(), id.clone())
        }

        fn close_count(&self) -> usize {
            *self.close_count.borrow()
        }
    }

    async fn wait_true(mut flag: watch::Receiver<bool>) {
        let _ = flag.wait_for(|set| *set).await;
    }

    impl MuseHost for FakeHost {
        fn mint_command_id(&self) -> String {
            let mut sequence = self.sequence.lock().unwrap();
            *sequence += 1;
            format!("turn-{sequence}")
        }

        fn command(
            &self,
            method: &str,
            params: Value,
            options: MuseCommandOptions,
        ) -> MuseRpcFuture {
            let given = options.command_id.clone();
            self.calls
                .lock()
                .unwrap()
                .push((method.to_owned(), params, given.clone()));
            let command_id = given.unwrap_or_else(|| self.mint_command_id());
            let answer = match method {
                "session/start" => json!({ "session": { "sessionId": "session-1" } }),
                "turn/start" => {
                    *self.active_turn_id.lock().unwrap() = Some(command_id.clone());
                    self.started.send_replace(true);
                    if let Some(on_turn) = &self.on_turn {
                        on_turn(self);
                    }
                    if !self.acknowledge_turn {
                        return Box::pin(std::future::pending());
                    }
                    json!({ "turnId": command_id })
                }
                _ => json!({}),
            };
            Box::pin(std::future::ready(Ok(answer)))
        }

        fn request(&self, _method: &str, _params: Value) -> MuseRpcFuture {
            Box::pin(std::future::ready(Ok(json!({}))))
        }

        fn on_notification(&self, handler: MuseNotificationHandler) {
            *self.handler.lock().unwrap() = Some(handler);
        }

        fn on_protocol_error(&self, _handler: MuseProtocolErrorHandler) {}

        fn on_server_request(&self, _handler: MuseServerRequestHandler) {}

        fn closed(&self) -> BoxFuture<'static, ()> {
            Box::pin(wait_true(self.connection_closed.subscribe()))
        }

        fn granted_capabilities(&self) -> Vec<String> {
            Vec::new()
        }

        fn exited(&self) -> BoxFuture<'static, MuseProcessExit> {
            Box::pin(std::future::pending())
        }

        fn stderr_tail(&self) -> Vec<String> {
            Vec::new()
        }

        fn close(&self) -> BoxFuture<'static, Result<(), String>> {
            self.close_count.send_modify(|count| *count += 1);
            self.connection_closed.send_replace(true);
            Box::pin(std::future::ready(Ok(())))
        }
    }

    struct Fixture {
        host: Arc<FakeHost>,
        created: Arc<Mutex<Vec<MuseSdkHostOptions>>>,
        service: Arc<MuseTextGeneration>,
    }

    fn fixture(
        on_turn: Option<OnTurn>,
        acknowledge_turn: bool,
        model_catalog: Option<Vec<Value>>,
    ) -> Fixture {
        let host = Arc::new(FakeHost {
            handler: Mutex::new(None),
            sequence: Mutex::new(0),
            active_turn_id: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
            on_turn,
            acknowledge_turn,
            started: watch::channel(false).0,
            connection_closed: watch::channel(false).0,
            close_count: watch::channel(0).0,
        });
        let created = Arc::new(Mutex::new(Vec::new()));
        let (opened, seen) = (Arc::clone(&host), Arc::clone(&created));
        let create_host: CreateMuseHostFn = Arc::new(move |options, _| {
            seen.lock().unwrap().push(options);
            let host: Arc<dyn MuseHost> = opened.clone();
            Box::pin(std::future::ready(Ok(host)))
        });
        let service = Arc::new(make_muse_text_generation(
            MuseSettings {
                enabled: true,
                binary_path: "muse".to_owned(),
                custom_models: Vec::new(),
            },
            MuseTextGenerationOptions {
                environment: None,
                model_catalog: model_catalog.map(|models| {
                    let catalog: MuseModelCatalogFn =
                        Arc::new(move || Box::pin(std::future::ready(models.clone())));
                    catalog
                }),
                create_host,
                branch_names: Arc::new(PlainBranchNames),
            },
        ));
        Fixture {
            host,
            created,
            service,
        }
    }

    fn finish(host: &FakeHost, text: &str) {
        host.emit(
            "item/updated",
            json!({ "item": { "itemId": "answer", "kind": "agentMessage", "text": "partial" } }),
        );
        host.emit(
            "item/completed",
            json!({ "item": {
                "itemId": "answer", "kind": "agentMessage", "revision": 2, "text": text,
            } }),
        );
        host.emit("turn/completed", json!({ "terminal": "completed" }));
    }

    fn finishing() -> Option<OnTurn> {
        Some(Box::new(|host| {
            finish(host, r#"{"title":"Fix login form"}"#)
        }))
    }

    fn selection(effort: Option<&str>) -> ModelSelection {
        ModelSelection {
            instance_id: "muse".to_owned(),
            model: MODEL.to_owned(),
            options: effort.map(|effort| {
                vec![ProviderOptionSelection {
                    id: "reasoningEffort".to_owned(),
                    value: OptionValue::String(effort.to_owned()),
                }]
            }),
        }
    }

    async fn title_with(
        service: &MuseTextGeneration,
        selection: &ModelSelection,
    ) -> Result<String, TextGenerationError> {
        let input = ThreadTitlePromptInput {
            linked_context: None,
            message: "Fix the login form".to_owned(),
            project_title: None,
            previous_title: None,
            fork_source: None,
            attachments: None,
            instructions: None,
        };
        tokio::time::timeout(HANG, service.generate_thread_title(selection, &input))
            .await
            .expect("title generation hangs")
    }

    async fn title(service: &MuseTextGeneration) -> Result<String, TextGenerationError> {
        title_with(service, &selection(Some("high"))).await
    }

    #[tokio::test]
    async fn validates_the_final_item_once_and_closes_an_isolated_restrictive_host() {
        let test = fixture(finishing(), true, None);
        assert_eq!(title(&test.service).await.unwrap(), "Fix login form");
        {
            let created = test.created.lock().unwrap();
            assert_eq!(created.len(), 1);
            assert_eq!(created[0].read_only, Some(true));
            assert_eq!(created[0].session_logging, Some(true));
            let cwd = created[0].cwd.as_deref().unwrap();
            assert_ne!(cwd, CWD);
            assert!(!Path::new(cwd).exists());
        }
        let (session, _) = test.host.call("session/start");
        assert_eq!(session["providerId"], "meta");
        assert_eq!(session["modelId"], MODEL);
        assert_eq!(session["approvalMode"], "denyUnmatched");
        let (turn, command_id) = test.host.call("turn/start");
        assert_eq!(turn["reasoningEffort"], "high");
        assert_eq!(command_id.as_deref(), Some("turn-1"));
        assert_eq!(test.host.close_count(), 1);
    }

    #[tokio::test]
    async fn uses_low_effort_by_default_and_normalizes_stale_efforts_against_the_model() {
        type Case = (
            Option<&'static str>,
            Option<&'static [&'static str]>,
            Option<&'static str>,
        );
        let cases: [Case; 5] = [
            (None, None, Some("low")),
            (None, Some(&["medium", "xhigh"]), Some("medium")),
            (Some("max"), Some(&["minimal", "max"]), Some("max")),
            (Some("ultra"), Some(&["medium", "xhigh"]), Some("medium")),
            (Some("high"), Some(&[]), None),
        ];
        for (saved, variants, expected) in cases {
            let entry = variants.map(|variants| json!({ "variants": variants }));
            let test = fixture(
                finishing(),
                true,
                Some(vec![json!({
                    "slug": MODEL,
                    "name": MODEL,
                    "isCustom": false,
                    "capabilities": muse_model_capabilities(entry.as_ref()),
                })]),
            );
            title_with(&test.service, &selection(saved)).await.unwrap();
            let (turn, _) = test.host.call("turn/start");
            assert_eq!(
                turn.get("reasoningEffort"),
                expected.map(|effort| json!(effort)).as_ref()
            );
        }
    }

    #[tokio::test]
    async fn ignores_output_and_terminal_notifications_for_another_turn() {
        let test = fixture(
            Some(Box::new(|host| {
                host.emit(
                    "item/completed",
                    json!({ "item": {
                        "itemId": "other-answer",
                        "kind": "agentMessage",
                        "turnId": "another-turn",
                        "text": r#"{"title":"Wrong title"}"#,
                    } }),
                );
                host.emit(
                    "turn/completed",
                    json!({ "turnId": "another-turn", "terminal": "completed" }),
                );
                finish(host, r#"{"title":"Fix login form"}"#);
            })),
            true,
            None,
        );
        assert_eq!(title(&test.service).await.unwrap(), "Fix login form");
        let (turn, command_id) = test.host.call("turn/start");
        assert_eq!(turn["sessionId"], "session-1");
        assert_eq!(command_id.as_deref(), Some("turn-1"));
    }

    #[tokio::test]
    async fn rejects_a_truncated_response_even_when_its_prefix_contains_valid_json() {
        let test = fixture(
            Some(Box::new(|host| {
                host.emit(
                    "item/completed",
                    json!({ "item": {
                        "itemId": "answer",
                        "kind": "agentMessage",
                        "text": r#"{"title":"Incomplete answer"}"#,
                        "truncated": true,
                    } }),
                );
                host.emit("turn/completed", json!({ "terminal": "completed" }));
            })),
            true,
            None,
        );
        title(&test.service).await.unwrap_err();
        assert_eq!(test.host.close_count(), 1);
    }

    #[tokio::test]
    async fn explains_a_failed_turn_by_muses_error_category() {
        const MESSAGE: &str = "API error 429: raw provider text";
        const USAGE: &str = "Muse Code usage limit reached. Try again after it resets.";
        const OTHER: &str = "Muse Code text generation failed. Check Muse login and availability on this Ortres server host.";
        const QUOTA: &str = "upstream 429: quota exceeded for this key";
        let error = |fields: Value| {
            let mut error = json!({ "message": MESSAGE });
            for (key, value) in fields.as_object().unwrap() {
                error[key] = value.clone();
            }
            error["retryable"] = json!(false);
            json!({ "terminal": "failed", "error": error })
        };
        let cases = [
            (
                error(json!({
                    "kind": "modelError",
                    "quota": { "limitKind": "tierLimit", "resetsAtMs": 1 },
                })),
                MESSAGE,
                USAGE,
            ),
            // Credential proxies can refuse with a 429 quota message and no quota object.
            (
                error(json!({ "kind": "modelError", "message": QUOTA })),
                QUOTA,
                USAGE,
            ),
            (
                error(json!({ "kind": "authRequired" })),
                MESSAGE,
                "Muse Code is not signed in. Run `muse login` on this Ortres server host.",
            ),
            (
                error(json!({ "kind": "modelError" })),
                MESSAGE,
                "Muse Code's model request failed. Try again or choose another Muse model.",
            ),
            (error(json!({ "kind": "stepLimit" })), MESSAGE, OTHER),
            (
                json!({ "terminal": "failed", "reason": QUOTA }),
                QUOTA,
                USAGE,
            ),
            (
                json!({ "terminal": "failed", "reason": "raw provider refusal" }),
                "raw provider refusal",
                OTHER,
            ),
        ];
        for (params, raw, detail) in cases {
            let test = fixture(
                Some(Box::new(move |host| {
                    host.emit("turn/completed", params.clone());
                })),
                true,
                None,
            );
            let failure = title(&test.service).await.unwrap_err();
            assert_eq!(failure.detail, detail);
            assert!(!failure.detail.contains(raw));
            assert_eq!(failure.cause.as_deref(), Some(raw));
            assert_eq!(test.host.close_count(), 1);
        }
    }

    #[tokio::test]
    async fn settles_a_completed_turn_even_when_its_start_acknowledgement_never_arrives() {
        let test = fixture(finishing(), false, None);
        assert_eq!(title(&test.service).await.unwrap(), "Fix login form");
        assert_eq!(test.host.close_count(), 1);
    }

    #[tokio::test]
    async fn settles_when_the_transport_closes_before_completion() {
        let test = fixture(None, true, None);
        let service = Arc::clone(&test.service);
        let pending = tokio::spawn(async move { title(&service).await });
        wait_true(test.host.started.subscribe()).await;
        test.host.connection_closed.send_replace(true);
        pending.await.unwrap().unwrap_err();
        assert_eq!(test.host.close_count(), 1);
    }

    #[tokio::test]
    async fn releases_the_host_when_interrupted_after_the_turn_starts() {
        let test = fixture(None, true, None);
        let service = Arc::clone(&test.service);
        let pending = tokio::spawn(async move { title(&service).await });
        wait_true(test.host.started.subscribe()).await;
        pending.abort();
        assert!(pending.await.unwrap_err().is_cancelled());
        tokio::time::timeout(HANG, wait_true(test.host.connection_closed.subscribe()))
            .await
            .expect("the host stays open");
        assert_eq!(test.host.close_count(), 1);
    }

    #[tokio::test]
    async fn denies_approval_requests_and_fails_the_noninteractive_request() {
        let test = fixture(
            Some(Box::new(|host| {
                host.emit(
                    "approval/requested",
                    json!({
                        "approvalId": "approval-1",
                        "currentRequirementId": "requirement-1",
                        "availableChoices": [{ "choiceId": "deny-1", "decision": "denied" }],
                    }),
                );
            })),
            true,
            None,
        );
        title(&test.service).await.unwrap_err();
        assert_eq!(
            test.host.call("approval/decide"),
            (
                json!({
                    "sessionId": "session-1",
                    "approvalId": "approval-1",
                    "requirementId": "requirement-1",
                    "choiceId": "deny-1",
                }),
                None
            )
        );
        assert_eq!(test.host.close_count(), 1);
    }
}
