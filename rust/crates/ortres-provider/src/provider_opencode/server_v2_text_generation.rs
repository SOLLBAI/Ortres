#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/v2/textGeneration.ts`. Generate endpoints return
//! 403 on the free tier; a temporary prompt session is used and removed.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::provider_core::server_text_generation_operations::{
    Request, Runner, decode_json_reply, without_investigation,
};
use crate::provider_core::server_text_generation_utils::TextGenerationError;
use crate::provider_opencode::server_open_code_runtime::parse_open_code_model_slug;
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::open_code_variant;
use crate::provider_opencode::server_open_code_server_owner::TreeError;
use crate::provider_opencode::server_text_generation::{AttachmentPathFn, WarningFn};
use crate::provider_opencode::server_v2_open_code2_client::{
    HttpClientError, OpenCode2Events, OpenCode2StreamEvent, OpenCodeClient,
};
use crate::provider_opencode::server_v2_open_code2_server::{OpenCode2Connection, OpenCode2Server};
use crate::server_attachment_prompt::is_provider_native_image_attachment;

const GENERATION_TIMEOUT: Duration = Duration::from_secs(3 * 60);
const SESSION_CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// A write call of the 2.x client, by its path: `session.create`, `session.prompt`,
/// `session.remove`, `session.interrupt` or `permission.reply`. It resolves to the call's value,
/// or to its error's text. Dropping it aborts the request.
pub type OpenCode2CallFn =
    Arc<dyn Fn(&'static str, Value) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;

/// The calls of a connection's own client.
pub fn open_code2_calls(connection: &OpenCode2Connection) -> OpenCode2CallFn {
    let client = connection.api.client.clone();
    Arc::new(move |call, input| {
        let client = client.clone();
        Box::pin(async move { client_call(&client, call, &input).await })
    })
}

async fn client_call(client: &OpenCodeClient, call: &str, input: &Value) -> Result<Value, String> {
    let answer = match call {
        "session.create" => client.session_create(input).await,
        "session.prompt" => client.session_prompt(input).await,
        "session.interrupt" => client.session_interrupt(input).await,
        "session.remove" => client.session_remove(input).await.map(|()| Value::Null),
        "permission.reply" => client.permission_reply(input).await.map(|()| Value::Null),
        _ => return Err(format!("The OpenCode 2 client has no {call} call.")),
    };
    answer.map_err(|error| error.to_string())
}

pub struct OpenCode2TextGenerationServices {
    pub server: Arc<OpenCode2Server>,
    /// `connection.client`: `open_code2_calls`.
    pub client: Arc<dyn Fn(&OpenCode2Connection) -> OpenCode2CallFn + Send + Sync>,
    pub resolve_attachment_path: AttachmentPathFn,
    pub log_warning: WarningFn,
}

/// The parts of an `OpenCode2Connection` a generation uses.
struct Connection {
    client: OpenCode2CallFn,
    external: bool,
    events: BoxFuture<'static, Result<OpenCode2Events, HttpClientError>>,
}

/// Provider error text stays in `cause`, outside `detail`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Text(String),
    Failed {
        detail: &'static str,
        cause: Option<String>,
    },
}

impl Outcome {
    fn failed(detail: &'static str) -> Self {
        Self::Failed {
            detail,
            cause: None,
        }
    }
}

fn failure(request: &Request, detail: &str, cause: Option<String>) -> TextGenerationError {
    TextGenerationError {
        operation: request.operation.as_str().to_owned(),
        detail: detail.to_owned(),
        cause,
    }
}

/// An error that is no `TextGenerationError`.
fn generation_failed(request: &Request, cause: String) -> TextGenerationError {
    failure(request, "OpenCode text generation failed.", Some(cause))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `Effect.timeout("5 seconds")` of a session call whose value does not matter.
async fn end_call(call: BoxFuture<'static, Result<Value, String>>) -> Result<(), String> {
    match tokio::time::timeout(SESSION_CALL_TIMEOUT, call).await {
        Ok(ended) => ended.map(drop),
        Err(elapsed) => Err(elapsed.to_string()),
    }
}

/// The temporary session, removed on its own task so a dropped generation removes it too.
struct TemporarySession {
    client: OpenCode2CallFn,
    log_warning: WarningFn,
    id: Option<String>,
}

impl TemporarySession {
    fn remove(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let id = self.id.take()?;
        let remove = (self.client)("session.remove", json!({ "sessionID": id }));
        let log_warning = Arc::clone(&self.log_warning);
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        Some(runtime.spawn(async move {
            if let Err(error) = end_call(remove).await {
                log_warning(&format!("OpenCode session.remove failed: {error}"));
            }
        }))
    }
}

impl Drop for TemporarySession {
    fn drop(&mut self) {
        drop(self.remove());
    }
}

/// Reads the event stream of one session until its generation ends.
struct GenerationEvents<'a> {
    client: &'a OpenCode2CallFn,
    log_warning: &'a WarningFn,
    session_id: &'a Mutex<Option<String>>,
    /// `(assistantMessageID, ordinal)` and the text, in the order they were first seen.
    texts: Vec<((Value, Value), String)>,
}

impl GenerationEvents<'_> {
    async fn outcome(mut self, mut events: OpenCode2Events) -> Outcome {
        let mut cause = None;
        while let Some(event) = events.next().await {
            match event {
                Ok(event) => {
                    if let Some(outcome) = self.read(event).await {
                        return outcome;
                    }
                }
                Err(error) => {
                    cause = Some(error.to_string());
                    break;
                }
            }
        }
        // The reply only arrives on this stream, so a lost stream ends the wait.
        Outcome::Failed {
            detail: "The OpenCode event stream was lost.",
            cause,
        }
    }

    fn is_own(&self, session_id: Option<&str>) -> bool {
        session_id.is_some() && lock(self.session_id).as_deref() == session_id
    }

    fn text(&self) -> Outcome {
        let texts: Vec<&str> = self.texts.iter().map(|(_, text)| text.as_str()).collect();
        Outcome::Text(js_trim(&texts.join("\n")).to_owned())
    }

    async fn read(&mut self, event: OpenCode2StreamEvent) -> Option<Outcome> {
        let event = match event {
            OpenCode2StreamEvent::Protocol(event) => event,
            // An execution end a newer server sent in a shape this build cannot read still ends
            // the generation, as it ends a turn in the adapter.
            OpenCode2StreamEvent::Terminal(ended) => {
                if !self.is_own(Some(&ended.session_id)) {
                    return None;
                }
                if ended.execution_type == "session.execution.succeeded" {
                    return Some(self.text());
                }
                return Some(Outcome::Failed {
                    detail: "OpenCode ended the generation in a way this version cannot read.",
                    cause: Some(json!(ended).to_string()),
                });
            }
            OpenCode2StreamEvent::Start(_) => return None,
        };
        let data = &event["data"];
        if !self.is_own(data["sessionID"].as_str()) {
            return None;
        }
        match event["type"].as_str()? {
            "session.text.ended" => {
                let key = (data["assistantMessageID"].clone(), data["ordinal"].clone());
                let text = data["text"].as_str().unwrap_or_default().to_owned();
                match self.texts.iter_mut().find(|(known, _)| *known == key) {
                    Some((_, known)) => *known = text,
                    None => self.texts.push((key, text)),
                }
                None
            }
            "permission.asked" => {
                let reply = (self.client)(
                    "permission.reply",
                    json!({
                        "sessionID": data["sessionID"],
                        "requestID": data["id"],
                        "decision": "reject",
                        "message": "Tools are not available while generating text.",
                    }),
                );
                if let Err(error) = reply.await {
                    (self.log_warning)(&format!("OpenCode permission.reply failed: {error}"));
                }
                None
            }
            "session.execution.succeeded" => Some(self.text()),
            "session.execution.failed" => Some(Outcome::Failed {
                detail: "OpenCode could not generate the text.",
                cause: Some(data["error"].to_string()),
            }),
            "session.execution.interrupted" => {
                Some(Outcome::failed("OpenCode stopped the generation."))
            }
            _ => None,
        }
    }
}

struct Generation<'a> {
    request: &'a Request,
    resolve_attachment_path: &'a AttachmentPathFn,
    log_warning: &'a WarningFn,
    timeout: Duration,
}

impl Generation<'_> {
    /// As in the adapter: an external server may not share T3's attachment directory, and OpenCode
    /// rejects the whole prompt if an attached file is missing.
    async fn images(&self, external: bool) -> Vec<Value> {
        let mut images = Vec::new();
        if external {
            return images;
        }
        for attachment in self.request.attachments.iter().flatten() {
            if !is_provider_native_image_attachment(attachment) {
                continue;
            }
            let Some(path) = (self.resolve_attachment_path)(attachment) else {
                continue;
            };
            if tokio::fs::try_exists(&path).await.unwrap_or(false) {
                let uri = reqwest::Url::from_file_path(&path)
                    .map_or_else(|()| format!("file://{path}"), String::from);
                images.push(json!({ "uri": uri, "name": attachment["name"] }));
            }
        }
        images
    }

    /// `runOnServer`.
    async fn run_on_server(&self, connection: Connection) -> Result<String, TextGenerationError> {
        let request = self.request;
        let selection = &request.model_selection;
        let Some(parsed) = parse_open_code_model_slug(Some(&selection.model)) else {
            return Err(failure(
                request,
                "OpenCode model selection must use the 'provider/model' format.",
                None,
            ));
        };
        let mut model = json!({ "providerID": parsed.provider_id, "id": parsed.model_id });
        if let Some(variant) = open_code_variant(selection, None) {
            model["variant"] = json!(variant);
        }
        let Connection {
            client,
            external,
            events,
        } = connection;
        let failed = |cause: String| generation_failed(request, cause);
        let session_id = Mutex::new(None);
        let mut session = TemporarySession {
            client: Arc::clone(&client),
            log_warning: Arc::clone(self.log_warning),
            id: None,
        };
        // Subscribed first: the stream is volatile, and the reply arrives on it.
        let events = events.await.map_err(|error| failed(error.to_string()))?;
        let reader = GenerationEvents {
            client: &client,
            log_warning: self.log_warning,
            session_id: &session_id,
            texts: Vec::new(),
        };
        let (ended, outcome) = oneshot::channel();
        let read_events = async {
            let _ = ended.send(reader.outcome(events).await);
            std::future::pending::<()>().await;
        };
        // The limit covers creating the session and sending the prompt as well, since either
        // request can stall while the event stream stays connected.
        let generate = async {
            let created = client(
                "session.create",
                json!({
                    "title": format!("Ortres {}", request.operation.as_str()),
                    "location": { "directory": request.cwd },
                    "model": model,
                    // Free models refuse denied read/shell permissions; ask and reject requests as
                    // they arrive.
                    "permissions": [{ "action": "*", "resource": "*", "effect": "ask" }],
                }),
            )
            .await?;
            let id = created["id"]
                .as_str()
                .ok_or("OpenCode session.create returned no session.")?;
            *lock(&session_id) = Some(id.to_owned());
            session.id = Some(id.to_owned());
            let mut prompt = json!({ "sessionID": id, "text": request.prompt });
            let images = self.images(external).await;
            if !images.is_empty() {
                prompt["files"] = json!(images);
            }
            client("session.prompt", prompt).await?;
            outcome.await.map_err(|error| error.to_string())
        };
        let result = {
            let bounded = tokio::time::timeout(self.timeout, generate);
            tokio::select! {
                result = bounded => result,
                () = read_events => return Err(failed("The event reader stopped.".to_owned())),
            }
        };
        let result = match result {
            Ok(result) => result.map_err(failed),
            Err(_) => {
                let started = lock(&session_id).clone();
                if let Some(id) = started {
                    let interrupt = client("session.interrupt", json!({ "sessionID": id }));
                    let _ = end_call(interrupt).await;
                }
                Ok(Outcome::failed(
                    "OpenCode did not finish generating in time.",
                ))
            }
        };
        if let Some(removed) = session.remove() {
            let _ = removed.await;
        }
        match result? {
            Outcome::Failed { detail, cause } => Err(failure(request, detail, cause)),
            Outcome::Text(text) if text.is_empty() => {
                Err(failure(request, "OpenCode returned empty output.", None))
            }
            Outcome::Text(text) => Ok(text),
        }
    }
}

async fn run(
    services: Arc<OpenCode2TextGenerationServices>,
    request: Request,
) -> Result<Value, TextGenerationError> {
    let generation = Generation {
        request: &request,
        resolve_attachment_path: &services.resolve_attachment_path,
        log_warning: &services.log_warning,
        timeout: GENERATION_TIMEOUT,
    };
    let generated = services
        .server
        .with_connection(|connection| {
            let client = (services.client)(&connection);
            let external = connection.external;
            let events = Box::pin(async move { connection.api.events().await });
            generation.run_on_server(Connection {
                client,
                external,
                events,
            })
        })
        .await;
    let raw = generated.map_err(|error| match error {
        TreeError::Use(error) => error,
        TreeError::Runtime(error) => generation_failed(&request, error.detail),
    })?;
    decode_json_reply(request.operation, &request.output_schema, "OpenCode", &raw)
}

/// `make`, up to `fromRunner`: the caller passes the runner to `from_runner` with its branch-name
/// formatters.
pub fn make(services: OpenCode2TextGenerationServices) -> Runner {
    let services = Arc::new(services);
    without_investigation(
        "OpenCode",
        Arc::new(move |request| Box::pin(run(Arc::clone(&services), request))),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::channel::mpsc;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_core::server_text_generation_operations::Operation;
    use crate::provider_opencode::server_open_code_runtime_environment::ProcessEnv;
    use crate::provider_opencode::server_v2_open_code2_client::test_server::{
        ApiServer, inbox_user, session_info,
    };
    use crate::provider_opencode::server_v2_open_code2_client::{
        OpenCode2Client, OpenCode2EventError, OpenCode2SilentStreamError, OpenCode2UnreadableStart,
        OpenCode2UnreadableTerminal,
    };
    use crate::provider_opencode::server_v2_open_code2_server::{
        OpenCode2Runtime, OpenCode2ServerInput,
    };
    use crate::provider_options::{ModelSelection, OptionValue, ProviderOptionSelection};

    type Event = Result<OpenCode2StreamEvent, OpenCode2EventError>;

    fn protocol(kind: &str, session_id: &str, mut data: Value) -> Event {
        data["sessionID"] = json!(session_id);
        Ok(OpenCode2StreamEvent::Protocol(
            json!({ "type": kind, "data": data }),
        ))
    }

    fn text(message: &str, ordinal: u64, text: &str) -> Event {
        let data = json!({ "assistantMessageID": message, "ordinal": ordinal, "text": text });
        protocol("session.text.ended", "ses", data)
    }

    fn unreadable(execution_type: &str, session_id: &str) -> Event {
        Ok(OpenCode2StreamEvent::Terminal(
            OpenCode2UnreadableTerminal {
                event_type: "unreadable.execution.ended".to_owned(),
                execution_type: execution_type.to_owned(),
                session_id: session_id.to_owned(),
            },
        ))
    }

    fn succeeded() -> Event {
        protocol("session.execution.succeeded", "ses", json!({}))
    }

    /// A fake server: the prompt call plays `events`.
    #[derive(Clone, Default)]
    struct Script {
        events: Vec<Event>,
        /// The stream ends after `events`.
        closes: bool,
        refuses_events: bool,
        external: bool,
        /// The call that fails, or with `hangs` never answers.
        fails: &'static str,
        hangs: &'static str,
        timeout: Option<Duration>,
    }

    type Calls = Vec<(&'static str, Value)>;

    struct Ran {
        result: Result<String, TextGenerationError>,
        calls: Calls,
        warnings: Vec<String>,
    }

    fn request() -> Request {
        Request {
            operation: Operation::GenerateThreadTitle,
            cwd: "/work".to_owned(),
            prompt: "Name it".to_owned(),
            output_schema: json!({ "type": "object" }),
            model_selection: ModelSelection {
                instance_id: "opencode".to_owned(),
                model: "opencode/big-pickle".to_owned(),
                options: None,
            },
            attachments: None,
            investigate: None,
        }
    }

    async fn generate(script: Script, request: Request) -> Ran {
        let calls = Arc::<Mutex<Calls>>::default();
        let warnings = Arc::<Mutex<Vec<String>>>::default();
        let (sender, stream) = mpsc::unbounded::<Event>();
        let sender = Mutex::new(Some(sender));
        let (recorded, played) = (Arc::clone(&calls), script.clone());
        let client: OpenCode2CallFn = Arc::new(move |call, input| {
            lock(&recorded).push((call, input));
            if call == "session.prompt" {
                let mut sender = lock(&sender);
                for event in played.events.clone() {
                    sender.as_ref().unwrap().unbounded_send(event).unwrap();
                }
                if played.closes {
                    *sender = None;
                }
            }
            if call == played.hangs {
                return Box::pin(std::future::pending());
            }
            let answer = if call == played.fails {
                Err(format!("{call} is down"))
            } else {
                Ok(json!({ "id": "ses" }))
            };
            Box::pin(async move { answer })
        });
        let events = if script.refuses_events {
            Err(HttpClientError::Status(500))
        } else {
            Ok(stream.boxed())
        };
        let warned = Arc::clone(&warnings);
        let log_warning: WarningFn = Arc::new(move |line| lock(&warned).push(line.to_owned()));
        let resolve_attachment_path: AttachmentPathFn =
            Arc::new(|attachment| attachment["path"].as_str().map(str::to_owned));
        let generation = Generation {
            request: &request,
            resolve_attachment_path: &resolve_attachment_path,
            log_warning: &log_warning,
            timeout: script.timeout.unwrap_or(GENERATION_TIMEOUT),
        };
        let connection = Connection {
            client,
            external: script.external,
            events: Box::pin(std::future::ready(events)),
        };
        let result = generation.run_on_server(connection).await;
        let calls = lock(&calls).clone();
        let warnings = lock(&warnings).clone();
        Ran {
            result,
            calls,
            warnings,
        }
    }

    fn external_server(url: &str, client: OpenCode2Client) -> OpenCode2Server {
        let runtime = OpenCode2Runtime {
            start: Arc::new(|_, _, _, _, _| panic!("a configured server is not started")),
            wait_exit: Arc::new(|_| Box::pin(std::future::pending())),
            is_running: Arc::new(|_| Box::pin(async { false })),
            close_server: Arc::new(|_| Box::pin(async {})),
        };
        OpenCode2Server::make(
            OpenCode2ServerInput {
                binary_path: "opencode".to_owned(),
                server_url: url.to_owned(),
                server_password: "secret-password".to_owned(),
                directory: "/work".to_owned(),
                environment: ProcessEnv::new(),
                prepare_environment: None,
                environment_key: None,
            },
            client,
            &(Arc::new(|bytes: &mut [u8]| bytes.fill(0)) as _),
            runtime,
        )
    }

    fn names(calls: &Calls) -> Vec<&'static str> {
        calls.iter().map(|(call, _)| *call).collect()
    }

    fn error(detail: &str, cause: Option<&str>) -> Result<String, TextGenerationError> {
        Err(failure(&request(), detail, cause.map(str::to_owned)))
    }

    #[tokio::test]
    async fn joins_the_texts_of_its_own_session_and_removes_it() {
        let other = json!({ "assistantMessageID": "m", "ordinal": 9, "text": "other" });
        let started = OpenCode2UnreadableStart {
            event_type: "unreadable.execution.started".to_owned(),
            session_id: "ses".to_owned(),
        };
        let events = vec![
            protocol("session.text.ended", "ses_other", other),
            protocol("session.execution.succeeded", "ses_other", json!({})),
            unreadable("session.execution.succeeded", "ses_other"),
            Ok(OpenCode2StreamEvent::Protocol(
                json!({ "type": "server.connected" }),
            )),
            Ok(OpenCode2StreamEvent::Start(started)),
            text("m", 0, " draft"),
            text("m", 1, "two \n"),
            text("m", 0, " one"),
            succeeded(),
        ];
        let mut request = request();
        request.model_selection.options = Some(vec![ProviderOptionSelection {
            id: "variant".to_owned(),
            value: OptionValue::String("high".to_owned()),
        }]);
        let ran = generate(
            Script {
                events,
                ..Script::default()
            },
            request,
        )
        .await;
        assert_eq!(ran.result, Ok("one\ntwo".to_owned()));
        assert_eq!(
            ran.calls,
            [
                (
                    "session.create",
                    json!({
                        "title": "Ortres generateThreadTitle",
                        "location": { "directory": "/work" },
                        "model": {
                            "providerID": "opencode",
                            "id": "big-pickle",
                            "variant": "high",
                        },
                        "permissions": [{ "action": "*", "resource": "*", "effect": "ask" }],
                    })
                ),
                (
                    "session.prompt",
                    json!({ "sessionID": "ses", "text": "Name it" })
                ),
                ("session.remove", json!({ "sessionID": "ses" })),
            ]
        );
        assert!(ran.warnings.is_empty());
    }

    #[tokio::test]
    async fn rejects_the_tools_a_model_asks_for() {
        let events = vec![
            protocol("permission.asked", "ses", json!({ "id": "per" })),
            text("m", 0, "done"),
            succeeded(),
        ];
        for fails in ["", "permission.reply"] {
            let script = Script {
                events: events.clone(),
                fails,
                ..Script::default()
            };
            let ran = generate(script, request()).await;
            assert_eq!(ran.result, Ok("done".to_owned()));
            let reply = ran
                .calls
                .iter()
                .find(|(call, _)| *call == "permission.reply");
            assert_eq!(
                reply.unwrap().1,
                json!({
                    "sessionID": "ses",
                    "requestID": "per",
                    "decision": "reject",
                    "message": "Tools are not available while generating text.",
                })
            );
            assert_eq!(ran.warnings.len(), usize::from(!fails.is_empty()));
        }
    }

    #[tokio::test]
    async fn says_how_a_generation_ended_without_text() {
        let failed = json!({ "error": { "message": "quota" } });
        let lost = Err(OpenCode2EventError::Silent(OpenCode2SilentStreamError));
        for (event, detail, cause) in [
            (
                protocol("session.execution.failed", "ses", failed),
                "OpenCode could not generate the text.",
                Some(r#"{"message":"quota"}"#),
            ),
            (
                protocol("session.execution.interrupted", "ses", json!({})),
                "OpenCode stopped the generation.",
                None,
            ),
            (
                unreadable("session.execution.failed", "ses"),
                "OpenCode ended the generation in a way this version cannot read.",
                Some(
                    r#"{"type":"unreadable.execution.ended","executionType":"session.execution.failed","sessionID":"ses"}"#,
                ),
            ),
            (
                lost,
                "The OpenCode event stream was lost.",
                Some("The OpenCode server stopped sending events."),
            ),
            (
                unreadable("session.execution.succeeded", "ses"),
                "OpenCode returned empty output.",
                None,
            ),
        ] {
            let script = Script {
                events: vec![event],
                ..Script::default()
            };
            let ran = generate(script, request()).await;
            assert_eq!(ran.result, error(detail, cause));
            assert_eq!(ran.calls.last().unwrap().0, "session.remove");
        }
        let script = Script {
            closes: true,
            ..Script::default()
        };
        assert_eq!(
            generate(script, request()).await.result,
            error("The OpenCode event stream was lost.", None)
        );
    }

    #[tokio::test]
    async fn a_failed_request_fails_the_generation() {
        let failed = "OpenCode text generation failed.";
        let script = Script {
            refuses_events: true,
            ..Script::default()
        };
        let ran = generate(script, request()).await;
        assert_eq!(
            ran.result,
            error(failed, Some("StatusCode: non 2xx status code (500)"))
        );
        assert!(ran.calls.is_empty());

        for (fails, calls) in [
            ("session.create", vec!["session.create"]),
            (
                "session.prompt",
                vec!["session.create", "session.prompt", "session.remove"],
            ),
        ] {
            let script = Script {
                fails,
                ..Script::default()
            };
            let ran = generate(script, request()).await;
            assert_eq!(ran.result, error(failed, Some(&format!("{fails} is down"))));
            assert_eq!(names(&ran.calls), calls);
        }

        let script = Script {
            events: vec![text("m", 0, "done"), succeeded()],
            fails: "session.remove",
            ..Script::default()
        };
        let ran = generate(script, request()).await;
        assert_eq!(ran.result, Ok("done".to_owned()));
        assert_eq!(
            ran.warnings,
            ["OpenCode session.remove failed: session.remove is down"]
        );

        let mut no_model = request();
        no_model.model_selection.model = "big-pickle".to_owned();
        let ran = generate(Script::default(), no_model).await;
        assert_eq!(
            ran.result,
            error(
                "OpenCode model selection must use the 'provider/model' format.",
                None
            )
        );
        assert!(ran.calls.is_empty());
    }

    #[tokio::test]
    async fn the_limit_covers_every_request_and_interrupts_a_started_session() {
        for (hangs, calls) in [
            ("session.create", vec!["session.create"]),
            (
                "session.prompt",
                vec![
                    "session.create",
                    "session.prompt",
                    "session.interrupt",
                    "session.remove",
                ],
            ),
        ] {
            let script = Script {
                hangs,
                timeout: Some(Duration::from_millis(1)),
                ..Script::default()
            };
            let ran = generate(script, request()).await;
            assert_eq!(
                ran.result,
                error("OpenCode did not finish generating in time.", None)
            );
            assert_eq!(names(&ran.calls), calls);
        }
    }

    #[tokio::test]
    async fn attaches_images_that_exist_unless_the_server_is_external() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a b.png");
        std::fs::write(&path, "png").unwrap();
        let attachment = |kind: &str, mime: &str, path: Option<String>| json!({ "type": kind, "mimeType": mime, "name": "a b.png", "path": path });
        let existing = path.to_string_lossy().into_owned();
        let missing = folder
            .path()
            .join("gone.png")
            .to_string_lossy()
            .into_owned();
        let mut with_images = request();
        with_images.attachments = Some(vec![
            attachment("image", "image/png", Some(existing.clone())),
            attachment("image", "image/png", Some(missing)),
            attachment("image", "image/png", None),
            attachment("file", "text/plain", Some(existing)),
        ]);
        let uri = String::from(reqwest::Url::from_file_path(&path).unwrap());
        assert!(uri.ends_with("/a%20b.png"));
        for (external, files) in [
            (false, json!([{ "uri": uri, "name": "a b.png" }])),
            (true, Value::Null),
        ] {
            let script = Script {
                events: vec![text("m", 0, "done"), succeeded()],
                external,
                ..Script::default()
            };
            let ran = generate(script, with_images.clone()).await;
            assert_eq!(ran.calls[1].1["files"], files);
        }
    }

    #[tokio::test]
    async fn generates_over_http_with_the_connections_own_client() {
        let durable = |kind: &str, seq: u64, mut data: Value| {
            data["sessionID"] = json!("ses_1");
            json!({
                "id": format!("evt_{seq}"),
                "created": 1,
                "type": kind,
                "durable": { "aggregateID": "ses_1", "seq": seq, "version": 1 },
                "data": data,
            })
        };
        let asked = json!({
            "id": "evt_0",
            "created": 1,
            "type": "permission.asked",
            "data": {
                "id": "per_1",
                "sessionID": "ses_1",
                "action": "read",
                "resources": ["*"],
            },
        });
        let reply = json!({
            "assistantMessageID": "msg_2",
            "ordinal": 0,
            "text": r#"{"title":"Named"}"#,
        });
        let played = vec![
            asked,
            durable("session.text.ended", 1, reply),
            durable("session.execution.succeeded", 2, json!({})),
        ];
        let mut http = ApiServer::start(move |request, events| {
            let target = request.target.as_str();
            match (request.method.as_str(), target) {
                ("GET", "/api/info") => (
                    200,
                    json!({
                        "version": "2.0.28",
                        "pid": 1,
                        "urls": [],
                        "paths": { "tmp": "/tmp" },
                    }),
                ),
                ("POST", "/api/session") => (200, json!({ "data": session_info("ses_1") })),
                ("POST", "/api/session/ses_1/prompt") => {
                    events.send_replace(played.clone());
                    (200, json!({ "data": inbox_user("ses_1", "Name it") }))
                }
                ("POST" | "DELETE", _) => (204, Value::Null),
                _ => (404, Value::Null),
            }
        })
        .await;
        let warnings = Arc::<Mutex<Vec<String>>>::default();
        let warned = Arc::clone(&warnings);
        let run = make(OpenCode2TextGenerationServices {
            server: Arc::new(external_server(&http.base_url, ApiServer::connector())),
            client: Arc::new(open_code2_calls),
            resolve_attachment_path: Arc::new(|_| None),
            log_warning: Arc::new(move |line| lock(&warned).push(line.to_owned())),
        });
        let mut named = request();
        named.output_schema = json!({
            "type": "object",
            "properties": { "title": { "type": "string" } },
            "required": ["title"],
        });
        assert_eq!(run(named).await, Ok(json!({ "title": "Named" })));
        assert_eq!(*lock(&warnings), Vec::<String>::new());

        let mut writes = Vec::new();
        while let Ok(request) = http.requests.try_recv() {
            if request.method != "GET" {
                writes.push((request.method, request.target));
            }
        }
        let write = |method: &str, target: &str| (method.to_owned(), target.to_owned());
        assert_eq!(
            writes,
            [
                write("POST", "/api/session"),
                write("POST", "/api/session/ses_1/prompt"),
                write("POST", "/api/session/ses_1/permission/per_1/reply"),
                write("DELETE", "/api/session/ses_1"),
            ]
        );
    }

    #[tokio::test]
    async fn an_unreachable_server_fails_without_its_password() {
        let refusing =
            OpenCode2Client::make(Arc::new(|_| Box::pin(async { Err("refused".to_owned()) })));
        let server = external_server("http://127.0.0.1:9", refusing);
        let run = make(OpenCode2TextGenerationServices {
            server: Arc::new(server),
            client: Arc::new(|_| panic!("no connection was made")),
            resolve_attachment_path: Arc::new(|_| None),
            log_warning: Arc::new(|_| {}),
        });
        let refused = run(request()).await.unwrap_err();
        assert_eq!(refused.operation, "generateThreadTitle");
        assert_eq!(refused.detail, "OpenCode text generation failed.");
        assert!(
            refused
                .cause
                .is_some_and(|cause| !cause.contains("secret-password"))
        );
    }
}
