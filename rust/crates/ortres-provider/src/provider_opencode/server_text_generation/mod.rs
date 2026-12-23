#![allow(dead_code)]
//! Port of `packages/provider-opencode/src/server/textGeneration.ts`. The server owner, the
//! external connection, the SDK client, the compatibility policy and attachment paths are passed
//! in. An SDK call resolves to the response envelope (`{ data }`); dropping it aborts the request.
//! The tagged errors become the `TextGenerationError`'s cause message.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use crate::provider_core::server_compatibility::{
    BrokenVersionDetailInput, ProviderCompatibilityLookup, broken_version_detail,
};
use crate::provider_core::server_text_generation_operations::{
    Request, Runner, decode_json_reply, without_investigation,
};
use crate::provider_core::server_text_generation_utils::TextGenerationError;
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::{
    open_code_variant, resolve_open_code_variant, to_open_code_file_parts,
};
use crate::provider_opencode::server_open_code_runtime::{
    OpenCodeFileAttachment, OpenCodeRuntimeError, ParsedOpenCodeModelSlug,
    parse_open_code_model_slug,
};
use crate::provider_opencode::server_open_code_runtime_inventory::SdkCallFn;
use crate::provider_opencode::server_open_code_server_owner::{
    OpenCodeServerOwner, OpenCodeServerProcess, TreeError,
};
use crate::provider_opencode::settings::OpenCodeSettings;
use crate::provider_options::get_model_selection_string_option_value;

const GENERATION_TIMEOUT: Duration = Duration::from_secs(3 * 60);
const SESSION_DELETE_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_ABORT_TIMEOUT: Duration = Duration::from_secs(10);

/// The `OpenCodeFlavor` fields text generation reads.
#[derive(Debug, Clone, Copy)]
pub struct OpenCodeTextFlavor {
    pub driver: &'static str,
    pub name: &'static str,
    pub variant_option_id: &'static str,
    pub agent_option_id: &'static str,
}

pub const OPENCODE_TEXT_FLAVOR: OpenCodeTextFlavor = OpenCodeTextFlavor {
    driver: "opencode",
    name: "OpenCode",
    variant_option_id: "variant",
    agent_option_id: "agent",
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeConnectInput {
    pub binary_path: String,
    pub directory: String,
    pub server_url: String,
    pub server_password: Option<String>,
}

/// `connectToOpenCodeServer`.
pub type ConnectFn = Arc<
    dyn Fn(
            OpenCodeConnectInput,
        ) -> Pin<
            Box<dyn Future<Output = Result<OpenCodeServerProcess, OpenCodeRuntimeError>> + Send>,
        > + Send
        + Sync,
>;

/// `createOpenCodeSdkClient` with `(base_url, directory, server_password)`.
pub type CreateClientFn = Arc<dyn Fn(String, String, Option<String>) -> SdkCallFn + Send + Sync>;

/// `host.resolveAttachmentPath`, given the `ChatAttachment`.
pub type AttachmentPathFn = Arc<dyn Fn(&Value) -> Option<String> + Send + Sync>;

pub struct OpenCodeTextGenerationServices {
    pub settings: OpenCodeSettings,
    pub flavor: OpenCodeTextFlavor,
    pub server_owner: Arc<OpenCodeServerOwner>,
    pub connect: ConnectFn,
    pub create_client: CreateClientFn,
    pub compatibility: Arc<ProviderCompatibilityLookup>,
    pub resolve_attachment_path: AttachmentPathFn,
}

/// Where a prompt went, for the tagged errors' messages.
struct PromptContext<'a> {
    request: &'a Request,
    session_id: &'a str,
    model: &'a ParsedOpenCodeModelSlug,
}

impl PromptContext<'_> {
    fn target(&self) -> String {
        format!(
            "for {} in {} using {}/{}",
            self.request.operation.as_str(),
            self.request.cwd,
            self.model.provider_id,
            self.model.model_id
        )
    }
}

fn failure(request: &Request, detail: &str, cause: Option<String>) -> TextGenerationError {
    TextGenerationError {
        operation: request.operation.as_str().to_string(),
        detail: detail.to_string(),
        cause,
    }
}

struct PromptFailure<'a> {
    name: Option<&'a str>,
    status_code: Option<i64>,
}

fn open_code_prompt_failure(error: &Value) -> Option<PromptFailure<'_>> {
    let error = error.as_object()?;
    let name = error
        .get("name")
        .and_then(Value::as_str)
        .map(js_trim)
        .filter(|name| !name.is_empty());
    let data = error.get("data");
    let status_code = data
        .and_then(|data| data.get("statusCode"))
        .and_then(Value::as_f64)
        .filter(|code| code.fract() == 0.0)
        .map(|code| code as i64);
    let has_message = data
        .and_then(|data| data.get("message"))
        .and_then(Value::as_str)
        .is_some_and(|message| !js_trim(message).is_empty());
    (name.is_some() || status_code.is_some() || has_message)
        .then_some(PromptFailure { name, status_code })
}

fn prompt_response_error_detail(error: &PromptFailure<'_>) -> String {
    let (name, status) = (error.name, error.status_code);
    if name == Some("ProviderAuthError") || matches!(status, Some(401 | 403)) {
        return "The model provider rejected the credentials. Check the provider's sign-in or API key in OpenCode.".to_string();
    }
    if status == Some(429) {
        return "The model provider's usage or rate limit was reached. Try again later."
            .to_string();
    }
    if name == Some("ContextOverflowError") {
        return "The prompt is too long for the selected model's context window.".to_string();
    }
    if name == Some("MessageAbortedError") {
        return "OpenCode stopped the generation.".to_string();
    }
    if let Some(status) = status {
        return format!("The model provider failed the request (HTTP {status}).");
    }
    "OpenCode could not generate the text.".to_string()
}

fn text_part(part: &Value) -> Option<&str> {
    if part.get("type")?.as_str()? != "text" {
        return None;
    }
    part.get("text")?.as_str()
}

fn text_response(parts: &[Value]) -> String {
    let joined: String = parts.iter().filter_map(text_part).collect();
    js_trim(&joined).to_string()
}

async fn abort_session(client: &SdkCallFn, id: &str) {
    // Best effort: the caller is already gone.
    let _ = tokio::time::timeout(
        SESSION_ABORT_TIMEOUT,
        client("session.abort", Some(json!({ "sessionID": id }))),
    )
    .await;
}

async fn delete_session(client: &SdkCallFn, id: &str) {
    let _ = tokio::time::timeout(
        SESSION_DELETE_TIMEOUT,
        client("session.delete", Some(json!({ "sessionID": id }))),
    )
    .await;
}

/// The session's finalizers, also run when the generation is cancelled or times out.
struct Session {
    client: SdkCallFn,
    id: String,
    prompting: bool,
    open: bool,
}

impl Session {
    async fn delete(mut self) {
        self.open = false;
        delete_session(&self.client, &self.id).await;
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.open {
            return;
        }
        let client = Arc::clone(&self.client);
        let id = std::mem::take(&mut self.id);
        // Disconnecting the HTTP request does not stop work in a shared or external server.
        let prompting = self.prompting;
        tokio::spawn(async move {
            if prompting {
                abort_session(&client, &id).await;
            }
            delete_session(&client, &id).await;
        });
    }
}

async fn prompt_session(
    services: &OpenCodeTextGenerationServices,
    request: &Request,
    model: &ParsedOpenCodeModelSlug,
    session: &mut Session,
) -> Result<String, TextGenerationError> {
    let selected_agent = get_model_selection_string_option_value(
        Some(&request.model_selection),
        services.flavor.agent_option_id,
    );
    let variant = open_code_variant(
        &request.model_selection,
        Some(services.flavor.variant_option_id),
    );
    let selected_variant =
        resolve_open_code_variant(&session.client, Some(model), variant.as_deref(), None).await;

    let file_parts = request
        .attachments
        .iter()
        .flatten()
        .filter(|attachment| attachment["type"] == "image")
        .flat_map(|attachment| {
            let image = OpenCodeFileAttachment {
                attachment_type: "image".to_string(),
                is_pasted_text: false,
                mime_type: attachment["mimeType"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                name: attachment["name"].as_str().unwrap_or_default().to_string(),
                size_bytes: attachment["sizeBytes"].as_i64().unwrap_or_default(),
            };
            to_open_code_file_parts(Some(&[image]), &|_| {
                (services.resolve_attachment_path)(attachment)
            })
        });

    let mut parts = vec![json!({ "type": "text", "text": request.prompt })];
    parts.extend(file_parts.map(|part| {
        json!({ "type": "file", "mime": part.mime, "filename": part.filename, "url": part.url })
    }));
    let mut body = json!({
        "sessionID": session.id,
        "model": { "providerID": model.provider_id, "modelID": model.model_id },
        "parts": parts,
    });
    if let Some(agent) = selected_agent.filter(|agent| !agent.is_empty()) {
        body["agent"] = json!(agent);
    }
    if let Some(variant) = selected_variant.filter(|variant| !variant.is_empty()) {
        body["variant"] = json!(variant);
    }

    session.prompting = true;
    let result = (session.client)("session.prompt", Some(body)).await;
    session.prompting = false;
    let context = PromptContext {
        request,
        session_id: &session.id,
        model,
    };
    let result = result.map_err(|_| {
        failure(
            request,
            "OpenCode session.prompt request failed.",
            Some(format!(
                "OpenCode prompt request failed {} (session {}).",
                context.target(),
                context.session_id
            )),
        )
    })?;

    let data = &result["data"];
    if let Some(error) = open_code_prompt_failure(&data["info"]["error"]) {
        let name = error
            .name
            .map(|name| format!(" {name}"))
            .unwrap_or_default();
        let status = error
            .status_code
            .map(|status| format!(", HTTP {status}"))
            .unwrap_or_default();
        return Err(failure(
            request,
            &prompt_response_error_detail(&error),
            Some(format!(
                "OpenCode prompt{name} failed {} (session {}{status}).",
                context.target(),
                context.session_id
            )),
        ));
    }
    let response_parts = data["parts"].as_array().map_or(&[][..], Vec::as_slice);
    let raw_text = text_response(response_parts);
    if raw_text.is_empty() {
        return Err(failure(
            request,
            "OpenCode returned empty output.",
            Some(format!(
                "OpenCode returned empty output {} (session {}, {} response parts, {} text parts).",
                context.target(),
                context.session_id,
                response_parts.len(),
                response_parts.iter().filter_map(text_part).count()
            )),
        ));
    }
    Ok(raw_text)
}

async fn run_against_server(
    services: &OpenCodeTextGenerationServices,
    request: &Request,
    model: &ParsedOpenCodeModelSlug,
    server: OpenCodeServerProcess,
) -> Result<String, TextGenerationError> {
    // Text generation does not open a session, so the shared session check never sees it.
    if let Some(broken) = broken_version_detail(BrokenVersionDetailInput {
        name: services.flavor.name.to_string(),
        version: server.version.clone(),
        advisory: (services.compatibility)(services.flavor.driver, &server.version),
        action: None,
    }) {
        return Err(failure(request, &broken, None));
    }
    let client = (services.create_client)(server.url, request.cwd.clone(), server.server_password);
    let operation = request.operation.as_str();
    let created = client(
        "session.create",
        Some(json!({
            "title": format!("Ortres {operation}"),
            // OpenCode Zen refuses free-model requests that carry no tools, so keep read.
            "permission": [
                { "permission": "*", "pattern": "*", "action": "deny" },
                { "permission": "read", "pattern": "*", "action": "allow" },
            ],
        })),
    )
    .await
    .map_err(|_| {
        failure(
            request,
            "OpenCode session.create request failed.",
            Some(format!(
                "OpenCode session creation request failed for {operation} in {}.",
                request.cwd
            )),
        )
    })?;
    let Some(id) = created["data"]["id"].as_str() else {
        return Err(failure(
            request,
            "OpenCode session.create returned no session payload.",
            Some(format!(
                "OpenCode session.create returned no session payload for {operation} in {}.",
                request.cwd
            )),
        ));
    };
    let mut session = Session {
        id: id.to_string(),
        client,
        prompting: false,
        open: true,
    };
    let output = prompt_session(services, request, model, &mut session).await;
    session.delete().await;
    output
}

async fn server_output(
    services: &OpenCodeTextGenerationServices,
    request: &Request,
    model: &ParsedOpenCodeModelSlug,
) -> Result<String, TextGenerationError> {
    let settings = &services.settings;
    let runtime_failure =
        |error: OpenCodeRuntimeError| failure(request, &error.detail, Some(error.detail.clone()));
    if !settings.server_url.is_empty() {
        let server = (services.connect)(OpenCodeConnectInput {
            binary_path: settings.binary_path.clone(),
            directory: request.cwd.clone(),
            server_url: settings.server_url.clone(),
            server_password: settings
                .server_password
                .as_str()
                .filter(|password| !password.is_empty())
                .map(str::to_string),
        })
        .await
        .map_err(runtime_failure)?;
        return run_against_server(services, request, model, server).await;
    }
    services
        .server_owner
        .with_server(|server| run_against_server(services, request, model, server))
        .await
        .map_err(|error| match error {
            TreeError::Runtime(error) => runtime_failure(error),
            TreeError::Use(error) => error,
        })
}

async fn run_open_code_json(
    services: Arc<OpenCodeTextGenerationServices>,
    timeout: Duration,
    request: Request,
) -> Result<Value, TextGenerationError> {
    let Some(model) = parse_open_code_model_slug(Some(&request.model_selection.model)) else {
        return Err(failure(
            &request,
            "OpenCode model selection must use the 'provider/model' format.",
            None,
        ));
    };
    let output = tokio::time::timeout(timeout, server_output(&services, &request, &model))
        .await
        .map_err(|_| {
            failure(
                &request,
                "OpenCode did not finish generating in time.",
                None,
            )
        })??;
    decode_json_reply(
        request.operation,
        &request.output_schema,
        "OpenCode",
        &output,
    )
}

fn open_code_runner(services: Arc<OpenCodeTextGenerationServices>, timeout: Duration) -> Runner {
    Arc::new(move |request| Box::pin(run_open_code_json(Arc::clone(&services), timeout, request)))
}

/// `makeOpenCodeTextGeneration`, up to `fromRunner`: the caller passes the runner to
/// `from_runner` with its branch-name formatters.
pub fn make_open_code_text_generation(services: OpenCodeTextGenerationServices) -> Runner {
    without_investigation(
        "OpenCode",
        open_code_runner(Arc::new(services), GENERATION_TIMEOUT),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_core::server_compatibility::CompatibilityAdvisory;
    use crate::provider_core::server_text_generation_operations::Operation;
    use crate::provider_opencode::server_open_code_server_owner::OpenCodeServerOwnerInput;
    use crate::provider_options::{ModelSelection, OptionValue, ProviderOptionSelection};
    use std::sync::Mutex;
    use std::time::Instant;
    use tokio::sync::Notify;

    #[derive(Clone, Default)]
    enum Prompt {
        #[default]
        Commit,
        Reply(Value),
        Fail,
        Hang,
        /// Answers once notified.
        Held(Arc<Notify>),
    }

    #[derive(Default)]
    struct State {
        starts: Vec<String>,
        /// `(method, base url, password, body)`.
        calls: Vec<(String, String, Option<String>, Value)>,
        prompts: Vec<Prompt>,
        prompt: Prompt,
        hang_create: bool,
        session_id: Option<String>,
        dropped: u32,
    }

    #[derive(Default)]
    struct Fake {
        state: Mutex<State>,
        changed: Notify,
    }

    impl Fake {
        fn state(&self) -> std::sync::MutexGuard<'_, State> {
            self.state.lock().expect("state")
        }

        async fn until(&self, done: impl Fn(&State) -> bool) {
            loop {
                let changed = self.changed.notified();
                if done(&self.state()) {
                    return;
                }
                changed.await;
            }
        }

        fn calls(&self, method: &str) -> Vec<(String, String, Option<String>, Value)> {
            self.state()
                .calls
                .iter()
                .filter(|call| call.0 == method)
                .cloned()
                .collect()
        }

        fn session_calls(&self) -> Vec<String> {
            self.state()
                .calls
                .iter()
                .filter(|call| call.0 == "session.abort" || call.0 == "session.delete")
                .map(|call| {
                    format!(
                        "{} {}",
                        call.0.trim_start_matches("session."),
                        call.3["sessionID"].as_str().expect("id")
                    )
                })
                .collect()
        }
    }

    /// Records that a hanging request was aborted.
    struct Aborted(Arc<Fake>);

    impl Drop for Aborted {
        fn drop(&mut self) {
            self.0.state().dropped += 1;
        }
    }

    fn create_client(fake: Arc<Fake>) -> CreateClientFn {
        Arc::new(move |base_url, _, password| {
            let fake = Arc::clone(&fake);
            Arc::new(move |method, body| {
                let body = body.unwrap_or_default();
                let mut state = fake.state();
                state
                    .calls
                    .push((method.to_string(), base_url.clone(), password.clone(), body));
                let session = state
                    .session_id
                    .clone()
                    .unwrap_or_else(|| format!("{base_url}/session"));
                let prompt = if state.prompts.is_empty() {
                    state.prompt.clone()
                } else {
                    state.prompts.remove(0)
                };
                let hang_create = state.hang_create;
                drop(state);
                fake.changed.notify_waiters();
                let fake = Arc::clone(&fake);
                Box::pin(async move {
                    let hang = async || {
                        let _aborted = Aborted(fake);
                        std::future::pending::<()>().await;
                    };
                    match method {
                        "provider.list" => Ok(json!({ "data": { "all": [
                            { "id": "openai", "models": { "gpt-5": { "id": "gpt-5" } } },
                        ] } })),
                        "session.create" => {
                            if hang_create {
                                hang().await;
                            }
                            Ok(json!({ "data": { "id": session } }))
                        }
                        "session.prompt" => match prompt {
                            Prompt::Commit => Ok(json!({ "data": { "parts": [{ "type": "text",
                                "text": r#"{"subject":"Improve OpenCode reuse","body":"b"}"# }] } })),
                            Prompt::Reply(data) => Ok(json!({ "data": data })),
                            Prompt::Fail => Err(OpenCodeRuntimeError::new(
                                "session.prompt",
                                "prompt transport failed",
                            )),
                            Prompt::Held(release) => {
                                release.notified().await;
                                Ok(json!({ "data": { "parts": [{ "type": "text",
                                    "text": r#"{"subject":"Other generation completed","body":""}"# }] } }))
                            }
                            Prompt::Hang => {
                                hang().await;
                                Ok(Value::Null)
                            }
                        },
                        _ => Ok(json!({ "data": true })),
                    }
                })
            })
        })
    }

    fn services(
        fake: &Arc<Fake>,
        server_url: &str,
        password: &str,
        environment_password: Option<&str>,
    ) -> OpenCodeTextGenerationServices {
        let started = Arc::clone(fake);
        let environment = environment_password.map(|password| {
            std::collections::HashMap::from([(
                "OPENCODE_SERVER_PASSWORD".to_string(),
                Some(password.to_string()),
            )])
        });
        let owner = OpenCodeServerOwner::make(
            OpenCodeServerOwnerInput {
                binary_path: "fake-opencode".to_string(),
                directory: "work".to_string(),
                server_password: None,
                environment,
                prepare_environment: None,
                environment_key: None,
                verify: None,
            },
            Arc::new(move |binary, _, _, environment, _| {
                let index = {
                    let mut state = started.state();
                    state.starts.push(binary);
                    state.starts.len()
                };
                Box::pin(async move {
                    Ok(OpenCodeServerProcess {
                        url: format!("http://127.0.0.1:{}", 4_300 + index),
                        server_password: environment.and_then(|environment| {
                            environment
                                .get("OPENCODE_SERVER_PASSWORD")
                                .cloned()
                                .flatten()
                        }),
                        version: "1.14.19".to_string(),
                    })
                })
            }),
            Arc::new(|_| Box::pin(std::future::pending())),
            Arc::new(|_| Box::pin(async { true })),
            Arc::new(|_| Box::pin(async {})),
        );
        OpenCodeTextGenerationServices {
            settings: OpenCodeSettings {
                binary_path: "fake-opencode".to_string(),
                server_url: server_url.to_string(),
                server_password: json!(password),
                ..OpenCodeSettings::default()
            },
            flavor: OPENCODE_TEXT_FLAVOR,
            server_owner: Arc::new(owner),
            connect: Arc::new(|input| {
                Box::pin(async move {
                    Ok(OpenCodeServerProcess {
                        url: input.server_url,
                        server_password: input.server_password,
                        version: "1.14.19".to_string(),
                    })
                })
            }),
            create_client: create_client(Arc::clone(fake)),
            compatibility: Arc::new(|_, _| None),
            resolve_attachment_path: Arc::new(|attachment| {
                Some(
                    std::env::temp_dir()
                        .join(attachment["id"].as_str()?)
                        .to_string_lossy()
                        .into_owned(),
                )
            }),
        }
    }

    fn local(fake: &Arc<Fake>) -> Runner {
        make_open_code_text_generation(services(fake, "", "", None))
    }

    fn request(model: &str, options: &[(&str, &str)]) -> Request {
        Request {
            operation: Operation::GenerateCommitMessage,
            cwd: "work".to_string(),
            prompt: "write".to_string(),
            output_schema: json!({ "type": "object",
                "properties": { "subject": { "type": "string" }, "body": { "type": "string" } },
                "required": ["subject", "body"] }),
            model_selection: ModelSelection {
                instance_id: "opencode".to_string(),
                model: model.to_string(),
                options: Some(
                    options
                        .iter()
                        .map(|(id, value)| ProviderOptionSelection {
                            id: id.to_string(),
                            value: OptionValue::String(value.to_string()),
                        })
                        .collect(),
                ),
            },
            attachments: None,
            investigate: None,
        }
    }

    fn commit() -> Request {
        request("openai/gpt-5", &[])
    }

    #[tokio::test]
    async fn omits_stale_reasoning_variants() {
        let fake = Arc::new(Fake::default());
        local(&fake)(request(
            "openai/gpt-5",
            &[("variant", "medium"), ("agent", "plan")],
        ))
        .await
        .expect("generates");
        let prompts = fake.calls("session.prompt");
        assert_eq!(prompts.len(), 1);
        assert_eq!(
            prompts[0].3["model"],
            json!({ "providerID": "openai", "modelID": "gpt-5" })
        );
        assert_eq!(prompts[0].3["agent"], "plan");
        assert!(prompts[0].3.get("variant").is_none());
    }

    #[tokio::test]
    async fn cancels_or_times_out_an_in_flight_session_creation_before_prompting() {
        let fake = Arc::new(Fake::default());
        fake.state().hang_create = true;
        let external = services(&fake, "http://127.0.0.1:9999", "secret-password", None);
        let timed_out = open_code_runner(Arc::new(external), Duration::from_millis(20))(commit())
            .await
            .expect_err("times out");
        assert_eq!(
            timed_out.detail,
            "OpenCode did not finish generating in time."
        );
        assert_eq!(fake.state().dropped, 1);

        let external = services(&fake, "http://127.0.0.1:9999", "secret-password", None);
        let generation = tokio::spawn(make_open_code_text_generation(external)(commit()));
        fake.until(|state| state.calls.len() == 2).await;
        generation.abort();
        assert!(generation.await.expect_err("cancelled").is_cancelled());
        assert_eq!(fake.state().dropped, 2);
        assert!(fake.calls("session.prompt").is_empty());
        assert!(fake.session_calls().is_empty());
    }

    #[tokio::test]
    async fn cancels_only_its_prompt_session_on_a_shared_server() {
        let fake = Arc::new(Fake::default());
        fake.state().session_id = Some("cancelled-session".to_string());
        fake.state().prompt = Prompt::Hang;
        let generate = local(&fake);
        let first = tokio::spawn(generate(commit()));
        fake.until(|state| state.calls.iter().any(|call| call.0 == "session.prompt"))
            .await;
        let release = Arc::new(Notify::new());
        fake.state().session_id = Some("other-session".to_string());
        fake.state().prompt = Prompt::Held(Arc::clone(&release));
        let second = tokio::spawn(generate(commit()));
        fake.until(|state| {
            state
                .calls
                .iter()
                .filter(|call| call.0 == "session.prompt")
                .count()
                == 2
        })
        .await;
        first.abort();
        assert!(first.await.expect_err("cancelled").is_cancelled());
        fake.until(|state| state.calls.iter().any(|call| call.0 == "session.delete"))
            .await;
        assert_eq!(
            fake.session_calls(),
            ["abort cancelled-session", "delete cancelled-session"]
        );
        assert_eq!(fake.state().dropped, 1);
        assert!(!second.is_finished());
        release.notify_one();
        let other = second.await.expect("joins").expect("generates");
        assert_eq!(other["subject"], "Other generation completed");
        assert_eq!(
            fake.session_calls(),
            [
                "abort cancelled-session",
                "delete cancelled-session",
                "delete other-session"
            ]
        );
        assert_eq!(fake.state().starts, ["fake-opencode"]);
        let urls: Vec<_> = fake
            .calls("session.prompt")
            .into_iter()
            .map(|call| call.1)
            .collect();
        assert_eq!(urls, ["http://127.0.0.1:4301"; 2]);
    }

    #[tokio::test]
    async fn excludes_generic_files_from_prompts() {
        let fake = Arc::new(Fake::default());
        let mut asked = commit();
        asked.attachments = Some(vec![
            json!({ "type": "image", "id": "a", "name": "screenshot.png",
                "mimeType": "image/png", "sizeBytes": 3 }),
            json!({ "type": "file", "id": "b", "name": "report.pdf",
                "mimeType": "application/pdf", "sizeBytes": 42 }),
        ]);
        local(&fake)(asked).await.expect("generates");
        let parts = fake.calls("session.prompt")[0].3["parts"].clone();
        assert_eq!(parts.as_array().map(Vec::len), Some(2));
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[1]["type"], "file");
        assert_eq!(parts[1]["filename"], "screenshot.png");
    }

    #[tokio::test]
    async fn gives_up_and_aborts_the_session_when_a_prompt_never_settles() {
        let fake = Arc::new(Fake::default());
        fake.state().prompt = Prompt::Hang;
        let shared = Arc::new(services(&fake, "", "", None));
        let began = Instant::now();
        let error = open_code_runner(shared, Duration::from_millis(50))(commit())
            .await
            .expect_err("times out");
        assert!(began.elapsed() >= Duration::from_millis(50));
        assert_eq!(error.detail, "OpenCode did not finish generating in time.");
        fake.until(|state| state.calls.iter().any(|call| call.0 == "session.delete"))
            .await;
        assert_eq!(fake.state().dropped, 1);
        assert_eq!(fake.calls("session.abort").len(), 1);
    }

    #[tokio::test]
    async fn uses_an_environment_only_password_for_a_local_server() {
        let fake = Arc::new(Fake::default());
        let generate =
            make_open_code_text_generation(services(&fake, "", "", Some("environment-password")));
        generate(commit()).await.expect("generates");
        assert_eq!(
            fake.calls("session.prompt")[0].2.as_deref(),
            Some("environment-password")
        );
    }

    #[tokio::test]
    async fn reports_empty_output_for_malformed_and_blank_parts() {
        let fake = Arc::new(Fake::default());
        fake.state().prompt = Prompt::Reply(
            json!({ "parts": [null, { "type": "tool" }, { "type": "text", "text": "   " }] }),
        );
        let error = local(&fake)(commit()).await.expect_err("empty");
        assert_eq!(error.detail, "OpenCode returned empty output.");
        assert_eq!(
            error.cause.as_deref(),
            Some(
                "OpenCode returned empty output for generateCommitMessage in work using \
                 openai/gpt-5 (session http://127.0.0.1:4301/session, 3 response parts, \
                 1 text parts)."
            )
        );
        assert_eq!(
            fake.session_calls(),
            ["delete http://127.0.0.1:4301/session"]
        );
    }

    #[tokio::test]
    async fn maps_prompt_errors_to_fixed_details() {
        for (error, raw_text, detail) in [
            (
                json!({ "name": "APIError", "data": { "message": "Org quota secret-org exceeded",
                    "statusCode": 429, "isRetryable": true } }),
                "secret-org",
                "The model provider's usage or rate limit was reached. Try again later.",
            ),
            (
                json!({ "name": "APIError", "data": { "message": "<none>", "statusCode": 503,
                    "responseBody": "<title>Upstream gateway secret-host</title>" } }),
                "secret-host",
                "The model provider failed the request (HTTP 503).",
            ),
            (
                json!({ "name": "UnknownError",
                    "data": { "message": "Provider stack trace secret-token" } }),
                "secret-token",
                "OpenCode could not generate the text.",
            ),
        ] {
            let fake = Arc::new(Fake::default());
            fake.state().prompt = Prompt::Reply(json!({ "info": { "error": error }, "parts": [] }));
            let failed = local(&fake)(commit()).await.expect_err("fails");
            assert_eq!(failed.detail, detail);
            let cause = failed.cause.expect("cause");
            assert!(cause.contains(error["name"].as_str().expect("name")));
            assert!(!cause.contains(raw_text));
        }
    }

    #[tokio::test]
    async fn deletes_the_session_when_the_prompt_request_rejects() {
        let fake = Arc::new(Fake::default());
        fake.state().prompt = Prompt::Fail;
        let error = local(&fake)(commit()).await.expect_err("fails");
        assert_eq!(error.detail, "OpenCode session.prompt request failed.");
        assert_eq!(
            fake.session_calls(),
            ["delete http://127.0.0.1:4301/session"]
        );
    }

    #[tokio::test]
    async fn sends_no_variant_for_default_and_keeps_a_variant_named_default() {
        let fake = Arc::new(Fake::default());
        let generate = local(&fake);
        for value in ["t3:default", "default"] {
            generate(request("acme/custom-chat", &[("variant", value)]))
                .await
                .expect("generates");
        }
        let variants: Vec<_> = fake
            .calls("session.prompt")
            .into_iter()
            .map(|call| call.3.get("variant").cloned())
            .collect();
        assert_eq!(variants, [None, Some(json!("default"))]);
    }

    #[tokio::test]
    async fn parses_json_returned_as_plain_text() {
        let fake = Arc::new(Fake::default());
        fake.state().prompt = Prompt::Reply(json!({ "parts": [{ "type": "text",
            "text": "Here is the result:\n{\"subject\":\"Tighten OpenCode parsing\",\"body\":\"Handle JSON text output locally.\"}" }] }));
        assert_eq!(
            local(&fake)(commit()).await.expect("generates"),
            json!({ "subject": "Tighten OpenCode parsing",
                "body": "Handle JSON text output locally." })
        );
    }

    #[tokio::test]
    async fn does_not_send_a_local_password_to_a_configured_server() {
        let fake = Arc::new(Fake::default());
        let generate = make_open_code_text_generation(services(
            &fake,
            "http://127.0.0.1:9999",
            "",
            Some("local-secret"),
        ));
        generate(commit()).await.expect("generates");
        assert_eq!(fake.calls("session.prompt")[0].2, None);
    }

    #[tokio::test]
    async fn creates_no_session_on_a_broken_server_version() {
        let fake = Arc::new(Fake::default());
        let mut broken = services(&fake, "http://127.0.0.1:9999", "secret-password", None);
        broken.compatibility = Arc::new(|_, _| {
            Some(CompatibilityAdvisory {
                status: "broken".to_string(),
                recommended_version: None,
                recommended_range: Some(">=2.0.18".to_string()),
            })
        });
        let error = make_open_code_text_generation(broken)(commit())
            .await
            .expect_err("broken");
        assert!(error.detail.contains("OpenCode 1.14.19 does not work"));
        assert!(fake.calls("session.create").is_empty());
    }

    #[tokio::test]
    async fn reuses_a_configured_server_without_spawning() {
        let fake = Arc::new(Fake::default());
        let generate = make_open_code_text_generation(services(
            &fake,
            "http://127.0.0.1:9999",
            "secret-password",
            None,
        ));
        for _ in 0..2 {
            generate(commit()).await.expect("generates");
        }
        assert!(fake.state().starts.is_empty());
        assert_eq!(
            fake.session_calls(),
            ["delete http://127.0.0.1:9999/session"; 2]
        );
        let prompts = fake.calls("session.prompt");
        assert_eq!(prompts.len(), 2);
        for prompt in prompts {
            assert_eq!(prompt.1, "http://127.0.0.1:9999");
            assert_eq!(prompt.2.as_deref(), Some("secret-password"));
        }
    }

    #[tokio::test]
    async fn rejects_a_model_without_a_provider() {
        let fake = Arc::new(Fake::default());
        let error = local(&fake)(request("gpt-5", &[]))
            .await
            .expect_err("rejected");
        assert_eq!(
            error.detail,
            "OpenCode model selection must use the 'provider/model' format."
        );
    }
}
