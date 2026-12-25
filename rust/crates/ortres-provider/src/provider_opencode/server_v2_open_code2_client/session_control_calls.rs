//! The calls of the generated `@opencode/client` 2.0.28 that the adapter's turns, requests,
//! rollbacks and forks make: most of `session`, `session.form`, `permission.list` and `mcp`.

use std::sync::LazyLock;

use serde_json::{Value, json};

use super::{
    HttpMethod, Listed, OpenCodeClient, OpenCodeClientError, WriteCall, encode_uri_component,
    invalid_input, param,
};
use crate::provider_opencode::server_v2_open_code2_schema::{
    Field, SESSION_CREATE_RESPONSE, Schema, array, delivery, form_field, literal, message_id,
    model_ref, optional, optional_text, public_location_ref, record, required, revert, session_id,
    text, text_record,
};

const SESSION_ERRORS: [&str; 4] = [
    "UnauthorizedError",
    "InvalidRequestError",
    "SessionNotFoundError",
    "LocationNotFoundError",
];

fn data_of(schema: Schema) -> Schema {
    Schema::Struct(vec![required("data", schema)])
}

/// `Session.Inbox.Compaction` and `Session.Inbox.Synthetic`.
fn admitted(kind: &'static str, payload: Vec<Field>) -> Schema {
    let time = Schema::Struct(vec![required("created", Schema::DateMs)]);
    data_of(Schema::Struct(vec![
        required("id", message_id()),
        required("sessionID", session_id()),
        required("time", time),
        literal("type", kind),
        required("payload", Schema::Struct(payload)),
        required("delivery", delivery()),
    ]))
}

/// `Permission.Request`.
fn permission_request() -> Schema {
    let source = Schema::Struct(vec![literal("type", "tool"), text("messageID"), text("id")]);
    Schema::Struct(vec![
        required("id", Schema::StartsWith("per")),
        required("sessionID", session_id()),
        text("action"),
        required("resources", array(Schema::Text)),
        optional("save", array(Schema::Text)),
        optional("metadata", record()),
        optional("source", source),
        optional_text("message"),
    ])
}

/// `Form.Info`.
fn form_info() -> Schema {
    Schema::Struct(vec![
        required("id", Schema::StartsWith("frm_")),
        text("sessionID"),
        text("title"),
        optional("metadata", record()),
        required("fields", Schema::NonEmptyArray(Box::new(form_field()))),
    ])
}

static SESSION_ACTIVE_RESPONSE: LazyLock<Schema> = LazyLock::new(|| {
    let active = Schema::Struct(vec![literal("type", "running")]);
    data_of(Schema::Record(Box::new(session_id()), Box::new(active)))
});
static COMPACT_RESPONSE: LazyLock<Schema> = LazyLock::new(|| admitted("compaction", Vec::new()));
static SYNTHETIC_RESPONSE: LazyLock<Schema> = LazyLock::new(|| {
    let payload = vec![
        text("text"),
        optional_text("description"),
        optional("metadata", record()),
    ];
    admitted("synthetic", payload)
});
static REVERT_RESPONSE: LazyLock<Schema> = LazyLock::new(|| data_of(revert()));
static PERMISSION_LIST_RESPONSE: LazyLock<Schema> =
    LazyLock::new(|| data_of(array(permission_request())));
static FORM_LIST_RESPONSE: LazyLock<Schema> = LazyLock::new(|| data_of(array(form_info())));

static FORK_PAYLOAD: LazyLock<Schema> =
    LazyLock::new(|| Schema::Struct(vec![optional("before", message_id())]));
static MOVE_PAYLOAD: LazyLock<Schema> = LazyLock::new(public_location_ref);
static COMPACT_PAYLOAD: LazyLock<Schema> =
    LazyLock::new(|| Schema::Struct(vec![optional("id", message_id())]));
static SYNTHETIC_PAYLOAD: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Struct(vec![
        optional("id", message_id()),
        text("text"),
        optional_text("description"),
        optional("metadata", record()),
        optional("delivery", delivery()),
        optional("resume", Schema::Boolean),
    ])
});
static SWITCH_MODEL_PAYLOAD: LazyLock<Schema> =
    LazyLock::new(|| Schema::Struct(vec![required("model", model_ref())]));
static REVERT_PAYLOAD: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Struct(vec![
        required("messageID", message_id()),
        optional("files", Schema::Boolean),
    ])
});
static FORM_REPLY_PAYLOAD: LazyLock<Schema> = LazyLock::new(|| {
    let value = Schema::Union(vec![
        Schema::Text,
        Schema::Number,
        Schema::Boolean,
        array(Schema::Text),
    ]);
    let answer = Schema::Record(Box::new(Schema::Text), Box::new(value));
    Schema::Struct(vec![required("answer", answer)])
});
/// Limited to the parts of `Mcp.RemoteConfig` that Ortres sets.
static MCP_ADD_PAYLOAD: LazyLock<Schema> = LazyLock::new(|| {
    let config = Schema::Struct(vec![
        literal("type", "remote"),
        text("url"),
        optional("headers", text_record()),
        optional("oauth", Schema::Literal(false.into())),
    ]);
    Schema::Struct(vec![required("config", config)])
});

/// An ID as the part of a path.
fn segment(id: &str, key: &str, prefix: &str) -> Result<String, OpenCodeClientError> {
    if id.starts_with(prefix) {
        Ok(encode_uri_component(id))
    } else {
        let expected = format!("a string starting with \"{prefix}\"");
        Err(invalid_input(&expected, id.into(), key))
    }
}

fn session_path(session_id: &str, rest: &str) -> Result<String, OpenCodeClientError> {
    let id = segment(session_id, "sessionID", "ses")?;
    Ok(format!("/api/session/{id}{rest}"))
}

/// A form's owner can be the `"global"` sentinel, which is no session.
fn form_path(session_id: &str, form_id: &str, rest: &str) -> Result<String, OpenCodeClientError> {
    let form_id = segment(form_id, "formID", "frm_")?;
    let owner = encode_uri_component(session_id);
    Ok(format!("/api/session/{owner}/form/{form_id}{rest}"))
}

fn mcp_path(server: &str) -> String {
    format!("/api/experimental/mcp/{}", encode_uri_component(server))
}

fn post<'a>(path: String, body: Option<Value>, errors: &'a [&'a str]) -> WriteCall<'a> {
    WriteCall {
        method: HttpMethod::Post,
        path,
        params: Vec::new(),
        body,
        errors,
    }
}

impl OpenCodeClient {
    /// `client.session.active()`: the sessions with a running execution, in OpenCode's order.
    pub async fn session_active(&self) -> Result<Vec<String>, OpenCodeClientError> {
        let errors = ["UnauthorizedError", "InvalidRequestError"];
        let path = "/api/session/active";
        let answer: Value = self
            .call(path, Vec::new(), &SESSION_ACTIVE_RESPONSE, &errors)
            .await?;
        let active = answer["data"].as_object().into_iter().flatten();
        Ok(active.map(|(id, _)| id.clone()).collect())
    }

    /// `client.session.get(input)`: the `Session.Info`.
    pub async fn session_get(&self, session_id: &str) -> Result<Value, OpenCodeClientError> {
        let path = session_path(session_id, "")?;
        let mut answer: Value = self
            .call(
                &path,
                Vec::new(),
                &SESSION_CREATE_RESPONSE,
                &SESSION_ERRORS[..3],
            )
            .await?;
        Ok(answer["data"].take())
    }

    /// `client.session.fork(input)`: the new `Session.Info`, with the history before `before`.
    pub async fn session_fork(
        &self,
        session_id: &str,
        before: Option<&str>,
    ) -> Result<Value, OpenCodeClientError> {
        let body = match before {
            Some(before) => json!({ "before": before }),
            None => json!({}),
        };
        let errors = [
            "UnauthorizedError",
            "InvalidRequestError",
            "SessionNotFoundError",
            "LocationNotFoundError",
            "MessageNotFoundError",
        ];
        let call = post(
            session_path(session_id, "/fork")?,
            Some(FORK_PAYLOAD.decode(body)?),
            &errors,
        );
        let mut answer = self.write(call, &SESSION_CREATE_RESPONSE).await?;
        Ok(answer["data"].take())
    }

    /// `client.session.move(input)`.
    pub async fn session_move(
        &self,
        session_id: &str,
        directory: &str,
    ) -> Result<(), OpenCodeClientError> {
        let body = MOVE_PAYLOAD.decode(json!({ "directory": directory }))?;
        let path = session_path(session_id, "/move")?;
        self.write_without_content(post(path, Some(body), &SESSION_ERRORS[..3]))
            .await
    }

    /// `client.session.compact(input)`.
    pub async fn session_compact(
        &self,
        session_id: &str,
        id: &str,
    ) -> Result<(), OpenCodeClientError> {
        let body = COMPACT_PAYLOAD.decode(json!({ "id": id }))?;
        self.admit(session_id, "/compact", body, &COMPACT_RESPONSE)
            .await
    }

    /// `client.session.synthetic(input)`; `input` is its payload.
    pub async fn session_synthetic(
        &self,
        session_id: &str,
        input: Value,
    ) -> Result<(), OpenCodeClientError> {
        let body = SYNTHETIC_PAYLOAD.decode(input)?;
        self.admit(session_id, "/synthetic", body, &SYNTHETIC_RESPONSE)
            .await
    }

    async fn admit(
        &self,
        session_id: &str,
        endpoint: &str,
        body: Value,
        response: &Schema,
    ) -> Result<(), OpenCodeClientError> {
        let errors = [
            "UnauthorizedError",
            "InvalidRequestError",
            "ConflictError",
            "SessionNotFoundError",
            "LocationNotFoundError",
        ];
        let call = post(session_path(session_id, endpoint)?, Some(body), &errors);
        self.write(call, response).await.map(drop)
    }

    /// `client.session.command(input)`.
    pub async fn session_command(
        &self,
        session_id: &str,
        name: &str,
        text: &str,
    ) -> Result<(), OpenCodeClientError> {
        let errors = [
            "UnauthorizedError",
            "InvalidRequestError",
            "SessionNotFoundError",
            "LocationNotFoundError",
            "CommandNotFoundError",
            "CommandExecutionError",
        ];
        let body = json!({ "name": name, "text": text });
        let call = post(session_path(session_id, "/command")?, Some(body), &errors);
        self.write_without_content(call).await
    }

    /// `client.session.switchAgent(input)`.
    pub async fn session_switch_agent(
        &self,
        session_id: &str,
        agent: &str,
    ) -> Result<(), OpenCodeClientError> {
        let body = json!({ "agent": agent });
        let path = session_path(session_id, "/agent")?;
        self.write_without_content(post(path, Some(body), &SESSION_ERRORS))
            .await
    }

    /// `client.session.switchModel(input)`; `model` is a `Model.Ref`.
    pub async fn session_switch_model(
        &self,
        session_id: &str,
        model: Value,
    ) -> Result<(), OpenCodeClientError> {
        let body = SWITCH_MODEL_PAYLOAD.decode(json!({ "model": model }))?;
        let path = session_path(session_id, "/model")?;
        self.write_without_content(post(path, Some(body), &SESSION_ERRORS))
            .await
    }

    /// `client.session.revert.stage(input)`; with `files`, it also restores the files.
    pub async fn session_revert_stage(
        &self,
        session_id: &str,
        message_id: &str,
        files: bool,
    ) -> Result<(), OpenCodeClientError> {
        let errors = [
            "UnauthorizedError",
            "InvalidRequestError",
            "SessionNotFoundError",
            "LocationNotFoundError",
            "MessageNotFoundError",
            "SessionBusyError",
            "UnknownError",
        ];
        let body = REVERT_PAYLOAD.decode(json!({ "messageID": message_id, "files": files }))?;
        let path = session_path(session_id, "/revert/stage")?;
        self.write(post(path, Some(body), &errors), &REVERT_RESPONSE)
            .await
            .map(drop)
    }

    /// `client.session.revert.clear(input)`.
    pub async fn session_revert_clear(&self, session_id: &str) -> Result<(), OpenCodeClientError> {
        let call = WriteCall {
            method: HttpMethod::Delete,
            path: session_path(session_id, "/revert")?,
            params: Vec::new(),
            body: None,
            errors: &[
                "UnauthorizedError",
                "InvalidRequestError",
                "SessionNotFoundError",
                "LocationNotFoundError",
                "SessionBusyError",
                "UnknownError",
            ],
        };
        self.write_without_content(call).await
    }

    /// `client.session.revert.commit(input)`.
    pub async fn session_revert_commit(&self, session_id: &str) -> Result<(), OpenCodeClientError> {
        let errors = [
            "UnauthorizedError",
            "InvalidRequestError",
            "SessionNotFoundError",
            "LocationNotFoundError",
            "SessionBusyError",
        ];
        let path = session_path(session_id, "/revert/commit")?;
        self.write_without_content(post(path, None, &errors)).await
    }

    /// `client.session.inbox.cancel(input)`.
    pub async fn session_inbox_cancel(
        &self,
        session_id: &str,
        inbox_id: &str,
    ) -> Result<(), OpenCodeClientError> {
        let inbox_id = segment(inbox_id, "inboxID", "msg_")?;
        let call = WriteCall {
            method: HttpMethod::Delete,
            path: session_path(session_id, &format!("/inbox/{inbox_id}"))?,
            params: Vec::new(),
            body: None,
            errors: &SESSION_ERRORS[..3],
        };
        self.write_without_content(call).await
    }

    /// `client.session.instructions.entry.put(input)`.
    pub async fn session_put_instructions(
        &self,
        session_id: &str,
        key: &str,
        value: &str,
    ) -> Result<(), OpenCodeClientError> {
        let id = segment(session_id, "sessionID", "ses")?;
        let key = encode_uri_component(key);
        let call = WriteCall {
            method: HttpMethod::Put,
            path: format!("/api/experimental/session/{id}/instructions/entries/{key}"),
            params: Vec::new(),
            body: Some(json!({ "value": value })),
            errors: &[
                "UnauthorizedError",
                "InvalidRequestError",
                "SessionNotFoundError",
                "LocationNotFoundError",
                "InstructionEntryValueTooLargeError",
            ],
        };
        self.write_without_content(call).await
    }

    /// `client.permission.list(input)`: the open `Permission.Request`s.
    pub async fn permission_list(
        &self,
        session_id: &str,
    ) -> Result<Vec<Value>, OpenCodeClientError> {
        let path = session_path(session_id, "/permission")?;
        let listed: Listed = self
            .call(
                &path,
                Vec::new(),
                &PERMISSION_LIST_RESPONSE,
                &SESSION_ERRORS,
            )
            .await?;
        Ok(listed.data)
    }

    /// `client.session.form.list(input)`: the open `Form.Info`s.
    pub async fn form_list(&self, session_id: &str) -> Result<Vec<Value>, OpenCodeClientError> {
        let path = format!("/api/session/{}/form", encode_uri_component(session_id));
        let listed: Listed = self
            .call(&path, Vec::new(), &FORM_LIST_RESPONSE, &SESSION_ERRORS)
            .await?;
        Ok(listed.data)
    }

    /// `client.session.form.reply(input)`.
    pub async fn form_reply(
        &self,
        session_id: &str,
        form_id: &str,
        answer: Value,
    ) -> Result<(), OpenCodeClientError> {
        let errors = [
            "UnauthorizedError",
            "InvalidRequestError",
            "SessionNotFoundError",
            "LocationNotFoundError",
            "FormAlreadySettledError",
            "FormInvalidAnswerError",
            "FormNotFoundError",
        ];
        let body = FORM_REPLY_PAYLOAD.decode(json!({ "answer": answer }))?;
        let path = form_path(session_id, form_id, "/reply")?;
        self.write_without_content(post(path, Some(body), &errors))
            .await
    }

    /// `client.session.form.cancel(input)`; `message` tells the asker why nobody answered.
    pub async fn form_cancel(
        &self,
        session_id: &str,
        form_id: &str,
        message: Option<&str>,
    ) -> Result<(), OpenCodeClientError> {
        let params = message.map(|message| param("message", message));
        let call = WriteCall {
            method: HttpMethod::Delete,
            path: form_path(session_id, form_id, "")?,
            params: params.into_iter().collect(),
            body: None,
            errors: &[
                "UnauthorizedError",
                "InvalidRequestError",
                "SessionNotFoundError",
                "LocationNotFoundError",
                "FormAlreadySettledError",
                "FormNotFoundError",
            ],
        };
        self.write_without_content(call).await
    }

    /// `client.mcp.add(input)`; `config` is a remote server's.
    pub async fn mcp_add(
        &self,
        server: &str,
        directory: &str,
        config: Value,
    ) -> Result<(), OpenCodeClientError> {
        let call = WriteCall {
            method: HttpMethod::Put,
            path: mcp_path(server),
            params: vec![param("location[directory]", directory)],
            body: Some(MCP_ADD_PAYLOAD.decode(json!({ "config": config }))?),
            errors: &[
                "UnauthorizedError",
                "InvalidRequestError",
                "LocationNotFoundError",
                "ServiceUnavailableError",
            ],
        };
        self.write_without_content(call).await
    }

    /// `client.mcp.remove(input)`.
    pub async fn mcp_remove(
        &self,
        server: &str,
        directory: &str,
    ) -> Result<(), OpenCodeClientError> {
        let call = WriteCall {
            method: HttpMethod::Delete,
            path: mcp_path(server),
            params: vec![param("location[directory]", directory)],
            body: None,
            errors: &[
                "UnauthorizedError",
                "InvalidRequestError",
                "LocationNotFoundError",
                "ServiceUnavailableError",
                "McpServerNotFoundError",
            ],
        };
        self.write_without_content(call).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::test_server::{ApiRequest, ApiServer, session_info};
    use super::*;

    fn answer(request: &ApiRequest) -> (u16, Value) {
        let inbox = |kind: &str, payload: Value| {
            json!({
                "id": "msg_1",
                "sessionID": "ses_1",
                "time": { "created": 1 },
                "type": kind,
                "payload": payload,
                "delivery": "steer",
            })
        };
        let data = match (request.method.as_str(), request.target.as_str()) {
            ("GET", "/api/session/active") => json!({ "ses_1": { "type": "running" } }),
            ("GET", "/api/session/ses_1/permission") => json!([{
                "id": "per_1",
                "sessionID": "ses_1",
                "action": "shell",
                "resources": ["ls"],
            }]),
            ("GET", "/api/session/ses_1/form") => json!([{
                "id": "frm_1",
                "sessionID": "ses_1",
                "title": "Pick",
                "fields": [{ "type": "string", "key": "one" }],
            }]),
            ("GET", _) | ("POST", "/api/session/ses_1/fork") => session_info("ses_1"),
            ("POST", "/api/session/ses_1/compact") => inbox("compaction", json!({})),
            ("POST", "/api/session/ses_1/synthetic") => inbox("synthetic", json!({ "text": "x" })),
            ("POST", "/api/session/ses_1/revert/stage") => json!({ "messageID": "msg_1" }),
            _ => return (204, Value::Null),
        };
        (200, json!({ "data": data }))
    }

    #[tokio::test]
    async fn sends_each_call_to_its_endpoint() {
        let mut server = ApiServer::start(|request, _| answer(request)).await;
        let client = server.client();
        let id = "ses_1";

        let active = client.session_active().await.unwrap();
        assert_eq!(active, [id]);
        assert_eq!(client.session_get(id).await.unwrap()["id"], id);
        assert_eq!(client.session_fork(id, None).await.unwrap()["id"], id);
        client.session_fork(id, Some("msg_2")).await.unwrap();
        client.session_move(id, "/other").await.unwrap();
        client.session_compact(id, "msg_1").await.unwrap();
        let note = json!({ "text": "note", "resume": false });
        client.session_synthetic(id, note).await.unwrap();
        client.session_command(id, "review", "all").await.unwrap();
        client.session_switch_agent(id, "plan").await.unwrap();
        let model = json!({ "id": "gpt", "providerID": "openai" });
        client.session_switch_model(id, model).await.unwrap();
        let staged = client.session_revert_stage(id, "msg_1", false);
        staged.await.unwrap();
        client.session_revert_clear(id).await.unwrap();
        client.session_revert_commit(id).await.unwrap();
        client.session_inbox_cancel(id, "msg_1").await.unwrap();
        let put = client.session_put_instructions(id, "t3-code", "Be brief.");
        put.await.unwrap();
        assert_eq!(client.permission_list(id).await.unwrap()[0]["id"], "per_1");
        assert_eq!(client.form_list(id).await.unwrap()[0]["id"], "frm_1");
        let reply = client.form_reply(id, "frm_1", json!({ "one": "a" }));
        reply.await.unwrap();
        client.form_cancel(id, "frm_1", Some("gone")).await.unwrap();
        let config = json!({ "type": "remote", "url": "http://x.invalid", "oauth": false });
        client.mcp_add("t3 a", "/work", config).await.unwrap();
        client.mcp_remove("t3 a", "/work").await.unwrap();

        let mut sent = Vec::new();
        for _ in 0..21 {
            let request = server.requests.recv().await.unwrap();
            sent.push((
                format!("{} {}", request.method, request.target),
                request.body,
            ));
        }
        let expected = [
            ("GET /api/session/active", Value::Null),
            ("GET /api/session/ses_1", Value::Null),
            ("POST /api/session/ses_1/fork", json!({})),
            ("POST /api/session/ses_1/fork", json!({ "before": "msg_2" })),
            (
                "POST /api/session/ses_1/move",
                json!({ "directory": "/other" }),
            ),
            ("POST /api/session/ses_1/compact", json!({ "id": "msg_1" })),
            (
                "POST /api/session/ses_1/synthetic",
                json!({ "text": "note", "resume": false }),
            ),
            (
                "POST /api/session/ses_1/command",
                json!({ "name": "review", "text": "all" }),
            ),
            ("POST /api/session/ses_1/agent", json!({ "agent": "plan" })),
            (
                "POST /api/session/ses_1/model",
                json!({ "model": { "id": "gpt", "providerID": "openai" } }),
            ),
            (
                "POST /api/session/ses_1/revert/stage",
                json!({ "messageID": "msg_1", "files": false }),
            ),
            ("DELETE /api/session/ses_1/revert", Value::Null),
            ("POST /api/session/ses_1/revert/commit", Value::Null),
            ("DELETE /api/session/ses_1/inbox/msg_1", Value::Null),
            (
                "PUT /api/experimental/session/ses_1/instructions/entries/t3-code",
                json!({ "value": "Be brief." }),
            ),
            ("GET /api/session/ses_1/permission", Value::Null),
            ("GET /api/session/ses_1/form", Value::Null),
            (
                "POST /api/session/ses_1/form/frm_1/reply",
                json!({ "answer": { "one": "a" } }),
            ),
            (
                "DELETE /api/session/ses_1/form/frm_1?message=gone",
                Value::Null,
            ),
            (
                "PUT /api/experimental/mcp/t3%20a?location%5Bdirectory%5D=%2Fwork",
                json!({ "config": { "type": "remote", "url": "http://x.invalid", "oauth": false } }),
            ),
            (
                "DELETE /api/experimental/mcp/t3%20a?location%5Bdirectory%5D=%2Fwork",
                Value::Null,
            ),
        ];
        assert_eq!(sent, expected.map(|(line, body)| (line.to_owned(), body)));
    }

    #[tokio::test]
    async fn names_a_declared_error_and_refuses_a_foreign_id() {
        let busy = json!({ "_tag": "SessionBusyError", "sessionID": "ses_1", "message": "busy" });
        let server = ApiServer::start(move |_, _| (409, busy.clone())).await;
        let client = server.client();
        assert!(matches!(
            client.session_revert_commit("ses_1").await,
            Err(OpenCodeClientError::Declared {
                tag: "SessionBusyError",
                ..
            })
        ));
        for refused in [
            client.session_get("msg_1").await.map(drop),
            client.session_inbox_cancel("ses_1", "ses_1").await,
            client.form_cancel("global", "per_1", None).await,
        ] {
            assert!(matches!(refused, Err(OpenCodeClientError::Client(_))));
        }
    }
}
