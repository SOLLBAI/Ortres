//! The calls of the generated `@opencode/client` 2.0.28 that the adapter's turns, rules and shells
//! make: `rpc`, `shell`, `agent` and `session.update`.

use std::sync::LazyLock;

use serde_json::{Map, Value};

use super::{
    HttpMethod, Listed, OpenCodeClient, OpenCodeClientError, WriteCall, encode_uri_component,
    param, path_id, session_path,
};
use crate::provider_opencode::server_v2_open_code2_schema::{
    Schema, array, model_ref, optional, optional_text, positive, public_location_ref, record,
    required, ruleset, shell_info, shell_output, text, text_record,
};

fn located(data: Schema) -> Schema {
    Schema::Struct(vec![
        required("location", public_location_ref()),
        required("data", data),
    ])
}

/// `Agent.Info`.
fn agent_info() -> Schema {
    let request = Schema::Struct(vec![
        required("settings", record()),
        required("headers", text_record()),
        required("body", record()),
    ]);
    let mode = Schema::Literals(&["subagent", "primary", "all"]);
    Schema::Struct(vec![
        text("id"),
        text("name"),
        optional("model", model_ref()),
        required("request", request),
        optional_text("system"),
        optional_text("description"),
        required("mode", mode),
        required("hidden", Schema::Boolean),
        optional_text("color"),
        optional("steps", positive()),
        required("permissions", ruleset()),
    ])
}

static AGENT_LIST_RESPONSE: LazyLock<Schema> = LazyLock::new(|| located(array(agent_info())));
static SHELL_LIST_RESPONSE: LazyLock<Schema> = LazyLock::new(|| located(array(shell_info())));
static SHELL_GET_RESPONSE: LazyLock<Schema> = LazyLock::new(|| located(shell_info()));
static SHELL_OUTPUT_RESPONSE: LazyLock<Schema> = LazyLock::new(|| located(shell_output()));
static RPC_OUTPUT: LazyLock<Schema> =
    LazyLock::new(|| Schema::Struct(vec![optional("output", Schema::Unknown)]));
static SESSION_UPDATE_PAYLOAD: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Struct(vec![
        optional_text("title"),
        optional("metadata", record()),
        optional("permissions", ruleset()),
    ])
});

const LOCATED_ERRORS: [&str; 4] = [
    "UnauthorizedError",
    "InvalidRequestError",
    "LocationNotFoundError",
    "ServiceUnavailableError",
];
const SHELL_ERRORS: [&str; 5] = [
    "UnauthorizedError",
    "InvalidRequestError",
    "LocationNotFoundError",
    "ServiceUnavailableError",
    "ShellNotFoundError",
];

fn in_directory(directory: &str) -> Vec<(String, String)> {
    vec![param("location[directory]", directory)]
}

fn shell_path(id: &str, rest: &str) -> Result<String, OpenCodeClientError> {
    let input = Value::from(Map::from_iter([("id".to_owned(), Value::from(id))]));
    let id = encode_uri_component(path_id(&input, "id", "sh_")?);
    Ok(format!("/api/shell/{id}{rest}"))
}

impl OpenCodeClient {
    /// `client.agent.list(input)`: the listed `Agent.Info`s.
    pub async fn agent_list(&self, directory: &str) -> Result<Vec<Value>, OpenCodeClientError> {
        self.list("/api/agent", Some(directory), &AGENT_LIST_RESPONSE)
            .await
    }

    /// `client.rpc.call(input)`: `{ output? }`.
    pub async fn rpc_call(
        &self,
        rpc_id: &str,
        method: &str,
        directory: &str,
        input: Value,
    ) -> Result<Value, OpenCodeClientError> {
        let [rpc_id, method] = [rpc_id, method].map(encode_uri_component);
        let call = WriteCall {
            method: HttpMethod::Post,
            path: format!("/api/rpc/{rpc_id}/{method}"),
            params: in_directory(directory),
            body: Some(Value::from(Map::from_iter([("input".to_owned(), input)]))),
            errors: &[
                "UnauthorizedError",
                "InvalidRequestError",
                "LocationNotFoundError",
                "ServiceUnavailableError",
                "RpcError",
                "RpcInternalError",
            ],
        };
        self.write(call, &RPC_OUTPUT).await
    }

    /// `client.shell.list(input)`: the running `Shell.Info`s.
    pub async fn shell_list(&self, directory: &str) -> Result<Vec<Value>, OpenCodeClientError> {
        let params = in_directory(directory);
        let listed: Listed = self
            .call("/api/shell", params, &SHELL_LIST_RESPONSE, &LOCATED_ERRORS)
            .await?;
        Ok(listed.data)
    }

    /// `client.shell.get(input)`: the `Shell.Info`.
    pub async fn shell_get(&self, id: &str, directory: &str) -> Result<Value, OpenCodeClientError> {
        let path = shell_path(id, "")?;
        let params = in_directory(directory);
        let mut answer: Value = self
            .call(&path, params, &SHELL_GET_RESPONSE, &SHELL_ERRORS)
            .await?;
        Ok(answer["data"].take())
    }

    /// `client.shell.output(input)`: the `Shell.Output`; `cursor` counts bytes.
    pub async fn shell_output(
        &self,
        id: &str,
        directory: &str,
        cursor: u64,
        limit: u64,
    ) -> Result<Value, OpenCodeClientError> {
        let path = shell_path(id, "/output")?;
        let mut params = in_directory(directory);
        params.push(param("cursor", &cursor.to_string()));
        params.push(param("limit", &limit.to_string()));
        let mut answer: Value = self
            .call(&path, params, &SHELL_OUTPUT_RESPONSE, &SHELL_ERRORS)
            .await?;
        Ok(answer["data"].take())
    }

    /// `client.shell.remove(input)`.
    pub async fn shell_remove(&self, id: &str, directory: &str) -> Result<(), OpenCodeClientError> {
        let call = WriteCall {
            method: HttpMethod::Delete,
            path: shell_path(id, "")?,
            params: in_directory(directory),
            body: None,
            errors: &LOCATED_ERRORS,
        };
        self.write_without_content(call).await
    }

    /// `client.session.update(input)`.
    pub async fn session_update(&self, input: &Value) -> Result<(), OpenCodeClientError> {
        let call = WriteCall {
            method: HttpMethod::Patch,
            path: session_path(input, "")?,
            params: Vec::new(),
            body: Some(SESSION_UPDATE_PAYLOAD.decode(input.clone())?),
            errors: &[
                "UnauthorizedError",
                "InvalidRequestError",
                "SessionNotFoundError",
                "LocationNotFoundError",
            ],
        };
        self.write_without_content(call).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::test_server::ApiServer;
    use super::*;

    fn shell(id: &str) -> Value {
        json!({
            "id": id,
            "status": "running",
            "command": "sleep 1",
            "cwd": "/work",
            "shell": "sh",
            "file": "/tmp/out",
            "metadata": { "sessionID": "ses_1" },
            "time": { "started": 1 },
        })
    }

    #[tokio::test]
    async fn sends_each_call_to_its_endpoint() {
        let mut server = ApiServer::start(|request, _| {
            let location = json!({ "directory": "/work" });
            let data = match (request.method.as_str(), request.target.as_str()) {
                ("DELETE" | "PATCH", _) => return (204, Value::Null),
                ("POST", _) => return (200, json!({ "output": null })),
                (_, target) if target.starts_with("/api/shell?") => json!([shell("sh_1")]),
                (_, target) if target.contains("/output?") => {
                    json!({ "output": "x", "cursor": 1, "size": 1, "truncated": false })
                }
                _ => shell("sh_1"),
            };
            (200, json!({ "location": location, "data": data }))
        })
        .await;
        let client = server.client();
        assert_eq!(client.shell_list("/work").await.unwrap(), [shell("sh_1")]);
        let found = client.shell_get("sh_1", "/work").await.unwrap();
        assert_eq!(found, shell("sh_1"));
        let output = client.shell_output("sh_1", "/work", 3, 9).await.unwrap();
        assert_eq!(output["output"], "x");
        client.shell_remove("sh_1", "/work").await.unwrap();
        let input = json!({ "sessionID": "ses_1" });
        let answer = client.rpc_call("opencode.goal", "get", "/work", input);
        assert_eq!(answer.await.unwrap(), json!({ "output": null }));
        let update = json!({ "sessionID": "ses_1", "title": "New" });
        client.session_update(&update).await.unwrap();

        let mut sent = Vec::new();
        for _ in 0..6 {
            let request = server.requests.recv().await.unwrap();
            let line = format!("{} {}", request.method, request.target);
            sent.push((line, request.body));
        }
        let at = "location%5Bdirectory%5D=%2Fwork";
        let output = format!("GET /api/shell/sh_1/output?{at}&cursor=3&limit=9");
        let input = json!({ "input": { "sessionID": "ses_1" } });
        assert_eq!(
            sent,
            [
                (format!("GET /api/shell?{at}"), Value::Null),
                (format!("GET /api/shell/sh_1?{at}"), Value::Null),
                (output, Value::Null),
                (format!("DELETE /api/shell/sh_1?{at}"), Value::Null),
                (format!("POST /api/rpc/opencode.goal/get?{at}"), input),
                (
                    "PATCH /api/session/ses_1".to_owned(),
                    json!({ "title": "New" })
                ),
            ]
        );
    }

    #[tokio::test]
    async fn names_a_missing_shell_and_refuses_a_foreign_id() {
        let missing = json!({ "_tag": "ShellNotFoundError", "id": "sh_1", "message": "gone" });
        let server = ApiServer::start(move |_, _| (404, missing.clone())).await;
        let client = server.client();
        assert!(matches!(
            client.shell_get("sh_1", "/work").await,
            Err(OpenCodeClientError::Declared {
                tag: "ShellNotFoundError",
                ..
            })
        ));
        assert!(matches!(
            client.shell_get("ses_1", "/work").await,
            Err(OpenCodeClientError::Client(_))
        ));
    }
}
