//! ACP v1/v2 handshake conversions, ported from the private helpers in
//! `packages/effect-acp/src/client.ts`. Inputs are values after the ACP schema decoded them.

use serde_json::{Map, Value};

use crate::acp_normalize::{normalize_config_options, normalize_tool_call_update};

fn field<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    value
        .and_then(Value::as_object)
        .and_then(|object| object.get(key))
}

/// Present and not `null` (JS `!= null`).
fn is_set(value: Option<&Value>) -> bool {
    value.is_some_and(|value| !value.is_null())
}

fn copy_if_present(target: &mut Map<String, Value>, source: &Map<String, Value>, key: &str) {
    if let Some(value) = source.get(key) {
        target.insert(key.to_string(), value.clone());
    }
}

fn js_number_string(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// JavaScript property key coercion for an `env` entry's `name`.
fn js_property_key(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => {
            if let Some(integer) = number.as_i64() {
                integer.to_string()
            } else {
                number
                    .as_f64()
                    .map(js_number_string)
                    .unwrap_or_else(|| number.to_string())
            }
        }
        Some(Value::Bool(true)) => "true".to_string(),
        Some(Value::Bool(false)) => "false".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_property_key(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

/// `isV2InitializeResponse`.
pub fn is_v2_initialize_response(response: &Value) -> bool {
    response
        .as_object()
        .is_some_and(|object| object.contains_key("info"))
}

fn normalize_env(env: &Value) -> Value {
    let Some(entries) = env.as_array() else {
        return Value::Object(Map::new());
    };
    // Object.fromEntries: a repeated name keeps its first position and takes the last value;
    // an absent `value` is undefined and disappears from JSON.
    let mut ordered: Vec<(String, Option<Value>)> = Vec::new();
    for entry in entries {
        let key = js_property_key(field(Some(entry), "name"));
        let value = field(Some(entry), "value").cloned();
        if let Some(existing) = ordered.iter_mut().find(|(known, _)| *known == key) {
            existing.1 = value;
        } else {
            ordered.push((key, value));
        }
    }
    let mut object = Map::new();
    for (key, value) in ordered {
        if let Some(value) = value {
            object.insert(key, value);
        }
    }
    Value::Object(object)
}

fn normalize_auth_method(method: &Value) -> Option<Value> {
    let record = method.as_object()?;
    let mut base = Map::new();
    base.insert(
        "id".to_string(),
        record.get("methodId").cloned().unwrap_or(Value::Null),
    );
    base.insert(
        "name".to_string(),
        record.get("name").cloned().unwrap_or(Value::Null),
    );
    copy_if_present(&mut base, record, "description");
    copy_if_present(&mut base, record, "_meta");
    let kind = record.get("type").and_then(Value::as_str);
    if kind == Some("env_var")
        && record.get("vars").is_some_and(Value::is_array)
        && record
            .get("vars")
            .and_then(Value::as_array)
            .is_some_and(|variables| {
                variables.iter().all(|variable| {
                    variable
                        .as_object()
                        .is_some_and(|entry| entry.get("name").is_some_and(Value::is_string))
                })
            })
    {
        let mut next = base;
        next.insert("type".to_string(), Value::String("env_var".to_string()));
        let variables: Vec<Value> = record
            .get("vars")
            .and_then(Value::as_array)
            .map(|variables| {
                variables
                    .iter()
                    .filter_map(|variable| {
                        let entry = variable.as_object()?;
                        let mut value = Map::new();
                        value.insert("name".to_string(), entry.get("name")?.clone());
                        if let Some(label) = entry.get("label").filter(|label| label.is_string()) {
                            value.insert("label".to_string(), label.clone());
                        }
                        Some(Value::Object(value))
                    })
                    .collect()
            })
            .unwrap_or_default();
        next.insert("vars".to_string(), Value::Array(variables));
        if let Some(link) = record.get("link").filter(|link| link.is_string()) {
            next.insert("link".to_string(), link.clone());
        }
        return Some(Value::Object(next));
    }
    if kind == Some("agent") {
        let mut next = base;
        next.insert("type".to_string(), Value::String("agent".to_string()));
        return Some(Value::Object(next));
    }
    if kind != Some("terminal") {
        return None;
    }
    let mut next = base;
    next.insert("type".to_string(), Value::String("terminal".to_string()));
    if let Some(args) = record.get("args").and_then(Value::as_array) {
        let strings: Vec<Value> = args
            .iter()
            .filter(|argument| argument.is_string())
            .cloned()
            .collect();
        next.insert("args".to_string(), Value::Array(strings));
    }
    if let Some(env) = record.get("env").filter(|env| env.is_array()) {
        next.insert("env".to_string(), normalize_env(env));
    }
    Some(Value::Object(next))
}

/// `normalizeInitializeResponse`.
pub fn normalize_initialize_response(response: &Value) -> Value {
    let capabilities = field(Some(response), "capabilities");
    let session = field(capabilities, "session");
    let prompt = field(session, "prompt");
    let mcp = field(session, "mcp");
    let mut output = Map::new();
    output.insert(
        "protocolVersion".to_string(),
        response
            .get("protocolVersion")
            .cloned()
            .unwrap_or(Value::Null),
    );
    output.insert(
        "agentInfo".to_string(),
        response.get("info").cloned().unwrap_or(Value::Null),
    );
    let mut agent_capabilities = Map::new();
    agent_capabilities.insert("loadSession".to_string(), Value::Bool(is_set(session)));
    let mut prompt_capabilities = Map::new();
    prompt_capabilities.insert(
        "image".to_string(),
        Value::Bool(is_set(field(prompt, "image"))),
    );
    prompt_capabilities.insert(
        "audio".to_string(),
        Value::Bool(is_set(field(prompt, "audio"))),
    );
    prompt_capabilities.insert(
        "embeddedContext".to_string(),
        Value::Bool(is_set(field(prompt, "embeddedContext"))),
    );
    agent_capabilities.insert(
        "promptCapabilities".to_string(),
        Value::Object(prompt_capabilities),
    );
    let mut mcp_capabilities = Map::new();
    mcp_capabilities.insert(
        "stdio".to_string(),
        Value::Bool(is_set(field(mcp, "stdio"))),
    );
    mcp_capabilities.insert("http".to_string(), Value::Bool(is_set(field(mcp, "http"))));
    mcp_capabilities.insert("acp".to_string(), Value::Bool(is_set(field(mcp, "acp"))));
    agent_capabilities.insert(
        "mcpCapabilities".to_string(),
        Value::Object(mcp_capabilities),
    );
    if is_set(session) {
        let mut session_capabilities = Map::new();
        for key in ["list", "resume", "close"] {
            session_capabilities.insert(key.to_string(), Value::Object(Map::new()));
        }
        for key in ["delete", "fork", "additionalDirectories"] {
            if is_set(field(session, key)) {
                session_capabilities.insert(key.to_string(), Value::Object(Map::new()));
            }
        }
        agent_capabilities.insert(
            "sessionCapabilities".to_string(),
            Value::Object(session_capabilities),
        );
    }
    if is_set(field(capabilities, "providers")) {
        agent_capabilities.insert("providers".to_string(), Value::Object(Map::new()));
    }
    let auth_methods = response.get("authMethods");
    let has_auth_methods = auth_methods
        .and_then(Value::as_array)
        .is_some_and(|methods| !methods.is_empty());
    if has_auth_methods {
        let mut auth = Map::new();
        auth.insert("logout".to_string(), Value::Object(Map::new()));
        agent_capabilities.insert("auth".to_string(), Value::Object(auth));
    }
    output.insert(
        "agentCapabilities".to_string(),
        Value::Object(agent_capabilities),
    );
    if let Some(methods) = auth_methods {
        let mapped: Vec<Value> = methods
            .as_array()
            .map(|methods| methods.iter().filter_map(normalize_auth_method).collect())
            .unwrap_or_default();
        output.insert("authMethods".to_string(), Value::Array(mapped));
    }
    if let Some(meta) = response.get("_meta") {
        output.insert("_meta".to_string(), meta.clone());
    }
    Value::Object(output)
}

/// `normalizeV2SessionSetupResponse`.
pub fn normalize_v2_session_setup_response(response: &Value) -> Value {
    let mut output = Map::new();
    if let Some(session_id) = response.get("sessionId") {
        output.insert("sessionId".to_string(), session_id.clone());
    }
    if let Some(config_options) = response.get("configOptions")
        && let Some(normalized) = normalize_config_options(Some(config_options))
    {
        output.insert("configOptions".to_string(), Value::Array(normalized));
    }
    if let Some(meta) = response.get("_meta") {
        output.insert("_meta".to_string(), meta.clone());
    }
    Value::Object(output)
}

/// `normalizePermissionRequest`. `request_id` is `context.requestId` (already a string).
pub fn normalize_permission_request(request: &Value, request_id: &str) -> Value {
    let subject = request.get("subject");
    let subject_object = subject.and_then(Value::as_object);
    let subject_type = field(subject, "type").and_then(Value::as_str);
    let tool_call = if subject_type == Some("tool_call")
        && subject_object.is_some_and(|object| object.contains_key("toolCall"))
    {
        normalize_tool_call_update(
            subject_object
                .and_then(|object| object.get("toolCall"))
                .unwrap_or(&Value::Null),
        )
    } else {
        let explicit_id = if subject_type == Some("command")
            && subject_object.is_some_and(|object| object.contains_key("toolCallId"))
        {
            field(subject, "toolCallId")
                .filter(|value| value.is_string())
                .cloned()
        } else {
            None
        };
        let mut tool_call = Map::new();
        tool_call.insert(
            "toolCallId".to_string(),
            explicit_id.unwrap_or_else(|| Value::String(request_id.to_string())),
        );
        tool_call.insert(
            "title".to_string(),
            request.get("title").cloned().unwrap_or(Value::Null),
        );
        tool_call.insert(
            "kind".to_string(),
            Value::String(
                if subject_type == Some("command") {
                    "execute"
                } else {
                    "other"
                }
                .to_string(),
            ),
        );
        Value::Object(tool_call)
    };
    let mut output = Map::new();
    output.insert(
        "sessionId".to_string(),
        request.get("sessionId").cloned().unwrap_or(Value::Null),
    );
    output.insert(
        "title".to_string(),
        request.get("title").cloned().unwrap_or(Value::Null),
    );
    if let Some(description) = request.get("description") {
        output.insert("description".to_string(), description.clone());
    }
    if let Some(subject) = subject {
        output.insert("subject".to_string(), subject.clone());
    }
    output.insert("toolCall".to_string(), tool_call);
    output.insert(
        "options".to_string(),
        request.get("options").cloned().unwrap_or(Value::Null),
    );
    if let Some(meta) = request.get("_meta") {
        output.insert("_meta".to_string(), meta.clone());
    }
    Value::Object(output)
}

/// `toV2McpServer`.
pub fn to_v2_mcp_server(server: &Value) -> Value {
    if server
        .as_object()
        .is_some_and(|object| object.contains_key("type"))
    {
        return server.clone();
    }
    let mut next = Map::new();
    next.insert("type".to_string(), Value::String("stdio".to_string()));
    if let Some(source) = server.as_object() {
        copy_if_present(&mut next, source, "name");
        copy_if_present(&mut next, source, "command");
        for key in ["args", "env", "_meta"] {
            copy_if_present(&mut next, source, key);
        }
    }
    Value::Object(next)
}

fn to_v2_without_mcp_servers(request: &Value) -> Map<String, Value> {
    match request {
        Value::Object(object) => {
            let mut rest = object.clone();
            rest.shift_remove("mcpServers");
            rest
        }
        _ => Map::new(),
    }
}

fn append_mcp_servers(output: &mut Map<String, Value>, request: &Value) {
    if let Some(servers) = request.get("mcpServers") {
        let mapped = match servers {
            Value::Array(items) => Value::Array(items.iter().map(to_v2_mcp_server).collect()),
            other => other.clone(),
        };
        output.insert("mcpServers".to_string(), mapped);
    }
}

/// `toV2ResumeRequest`.
pub fn to_v2_resume_request(request: &Value, replay_from: Option<&Value>) -> Value {
    let mut output = to_v2_without_mcp_servers(request);
    append_mcp_servers(&mut output, request);
    if let Some(replay_from) = replay_from {
        output.insert("replayFrom".to_string(), replay_from.clone());
    }
    Value::Object(output)
}

/// `toV2ForkRequest`.
pub fn to_v2_fork_request(request: &Value) -> Value {
    let mut output = to_v2_without_mcp_servers(request);
    append_mcp_servers(&mut output, request);
    Value::Object(output)
}

fn default_client_info() -> Value {
    let mut info = Map::new();
    info.insert("name".to_string(), Value::String("t3-code".to_string()));
    info.insert("version".to_string(), Value::String("unknown".to_string()));
    Value::Object(info)
}

/// `toV2InitializeRequest`.
pub fn to_v2_initialize_request(request: &Value) -> Value {
    let client_capabilities = request.get("clientCapabilities");
    let mut output = Map::new();
    output.insert("protocolVersion".to_string(), Value::Number(2.into()));
    let info = match request.get("clientInfo") {
        Some(client_info) if !client_info.is_null() => client_info.clone(),
        _ => default_client_info(),
    };
    output.insert("info".to_string(), info);
    let mut capabilities = Map::new();
    if field(client_capabilities, "auth").and_then(|auth| auth.get("terminal"))
        == Some(&Value::Bool(true))
    {
        let mut auth = Map::new();
        auth.insert("terminal".to_string(), Value::Object(Map::new()));
        capabilities.insert("auth".to_string(), Value::Object(auth));
    }
    if let Some(elicitation) =
        field(client_capabilities, "elicitation").filter(|elicitation| !elicitation.is_null())
    {
        capabilities.insert("elicitation".to_string(), elicitation.clone());
    }
    if let Some(meta) = field(client_capabilities, "_meta") {
        capabilities.insert("_meta".to_string(), meta.clone());
    }
    output.insert("capabilities".to_string(), Value::Object(capabilities));
    if let Some(meta) = request.get("_meta") {
        output.insert("_meta".to_string(), meta.clone());
    }
    Value::Object(output)
}

/// `toNegotiatingInitializeRequest`.
pub fn to_negotiating_initialize_request(request: &Value) -> Value {
    let Value::Object(mut output) = to_v2_initialize_request(request) else {
        return Value::Object(Map::new());
    };
    let client_capabilities = match request.get("clientCapabilities") {
        Some(capabilities) if !capabilities.is_null() => capabilities.clone(),
        _ => Value::Object(Map::new()),
    };
    output.insert("clientCapabilities".to_string(), client_capabilities);
    if let Some(client_info) = request.get("clientInfo") {
        output.insert("clientInfo".to_string(), client_info.clone());
    }
    Value::Object(output)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::{
        is_v2_initialize_response, normalize_initialize_response, normalize_permission_request,
        normalize_v2_session_setup_response, to_negotiating_initialize_request, to_v2_fork_request,
        to_v2_initialize_request, to_v2_mcp_server, to_v2_resume_request,
    };

    fn value(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    fn compact(value: &Value) -> String {
        serde_json::to_string(value).unwrap()
    }

    fn check(input: &str, expected: &str, run: impl FnOnce(&Value) -> Value) {
        assert_eq!(compact(&run(&value(input))), expected);
    }

    #[test]
    fn normalizes_a_full_initialize_response() {
        check(
            r#"{"protocolVersion":2,"info":{"name":"agent","version":"1.0"},"capabilities":{"session":{"prompt":{"image":{},"audio":null},"mcp":{"http":{},"acp":{}},"delete":{},"fork":null,"additionalDirectories":{}},"providers":{}},"authMethods":[{"type":"env_var","methodId":"key","name":"API key","description":"d","vars":[{"name":"K","label":"Key"},{"name":"L","label":3}],"link":"https://x"},{"type":"env_var","methodId":"bad","name":"Bad","vars":[{"label":"x"}]},{"type":"agent","methodId":"login","name":"Login","_meta":{"a":1}},{"type":"terminal","methodId":"term","name":"Terminal","args":["--login",3],"env":[{"name":"A","value":"1"},{"name":"B","value":"2"}]},{"type":"terminal","methodId":"t2","name":"T2","args":"x","env":null}],"_meta":{"m":1}}"#,
            r#"{"protocolVersion":2,"agentInfo":{"name":"agent","version":"1.0"},"agentCapabilities":{"loadSession":true,"promptCapabilities":{"image":true,"audio":false,"embeddedContext":false},"mcpCapabilities":{"stdio":false,"http":true,"acp":true},"sessionCapabilities":{"list":{},"resume":{},"close":{},"delete":{},"additionalDirectories":{}},"providers":{},"auth":{"logout":{}}},"authMethods":[{"id":"key","name":"API key","description":"d","type":"env_var","vars":[{"name":"K","label":"Key"},{"name":"L"}],"link":"https://x"},{"id":"login","name":"Login","_meta":{"a":1},"type":"agent"},{"id":"term","name":"Terminal","type":"terminal","args":["--login"],"env":{"A":"1","B":"2"}},{"id":"t2","name":"T2","type":"terminal"}],"_meta":{"m":1}}"#,
            normalize_initialize_response,
        );
    }

    #[test]
    fn normalizes_a_minimal_initialize_response() {
        check(
            r#"{"protocolVersion":2,"info":{"name":"a","version":"0"}}"#,
            r#"{"protocolVersion":2,"agentInfo":{"name":"a","version":"0"},"agentCapabilities":{"loadSession":false,"promptCapabilities":{"image":false,"audio":false,"embeddedContext":false},"mcpCapabilities":{"stdio":false,"http":false,"acp":false}}}"#,
            normalize_initialize_response,
        );
    }

    #[test]
    fn normalizes_an_empty_session_and_empty_auth_list() {
        check(
            r#"{"protocolVersion":2,"info":{"name":"a","version":"0"},"capabilities":{"session":{}},"authMethods":[]}"#,
            r#"{"protocolVersion":2,"agentInfo":{"name":"a","version":"0"},"agentCapabilities":{"loadSession":true,"promptCapabilities":{"image":false,"audio":false,"embeddedContext":false},"mcpCapabilities":{"stdio":false,"http":false,"acp":false},"sessionCapabilities":{"list":{},"resume":{},"close":{}}},"authMethods":[]}"#,
            normalize_initialize_response,
        );
    }

    #[test]
    fn drops_unknown_auth_methods_but_keeps_logout_for_a_non_empty_list() {
        check(
            r#"{"protocolVersion":2,"info":{"name":"a","version":"0"},"capabilities":{"session":null},"authMethods":[{"type":"oauth","methodId":"o","name":"O"}]}"#,
            r#"{"protocolVersion":2,"agentInfo":{"name":"a","version":"0"},"agentCapabilities":{"loadSession":false,"promptCapabilities":{"image":false,"audio":false,"embeddedContext":false},"mcpCapabilities":{"stdio":false,"http":false,"acp":false},"auth":{"logout":{}}},"authMethods":[]}"#,
            normalize_initialize_response,
        );
    }

    #[test]
    fn normalizes_session_setup_responses() {
        check(
            r#"{"sessionId":"s1","configOptions":[{"type":"select","configId":"model","name":"Model","currentValue":"a","options":[]},{"type":"x","configId":"q","name":"Q"}],"_meta":{"z":1},"modes":{"a":1}}"#,
            r#"{"sessionId":"s1","configOptions":[{"type":"select","id":"model","name":"Model","currentValue":"a","options":[]}],"_meta":{"z":1}}"#,
            normalize_v2_session_setup_response,
        );
        check(r#"{}"#, r#"{}"#, normalize_v2_session_setup_response);
        check(
            r#"{"sessionId":"s3","configOptions":[]}"#,
            r#"{"sessionId":"s3","configOptions":[]}"#,
            normalize_v2_session_setup_response,
        );
    }

    fn permission(input: &str, expected: &str) {
        check(input, expected, |request| {
            normalize_permission_request(request, "req-7")
        });
    }

    #[test]
    fn normalizes_permission_requests() {
        permission(
            r#"{"sessionId":"s","title":"Edit file?","description":"d","subject":{"type":"tool_call","toolCall":{"toolCallId":"tc1","title":"Edit","kind":"edit","content":[{"type":"zzz"}],"junk":1}},"options":[{"optionId":"o","name":"Allow","kind":"allow_once"}],"_meta":{"a":1}}"#,
            r#"{"sessionId":"s","title":"Edit file?","description":"d","subject":{"type":"tool_call","toolCall":{"toolCallId":"tc1","title":"Edit","kind":"edit","content":[{"type":"zzz"}],"junk":1}},"toolCall":{"toolCallId":"tc1","title":"Edit","kind":"edit","content":[{"type":"_t3_unknown","originalType":"zzz","raw":{"type":"zzz"}}]},"options":[{"optionId":"o","name":"Allow","kind":"allow_once"}],"_meta":{"a":1}}"#,
        );
        permission(
            r#"{"sessionId":"s","title":"Run ls?","subject":{"type":"command","toolCallId":"tc2","command":"ls"},"options":[]}"#,
            r#"{"sessionId":"s","title":"Run ls?","subject":{"type":"command","toolCallId":"tc2","command":"ls"},"toolCall":{"toolCallId":"tc2","title":"Run ls?","kind":"execute"},"options":[]}"#,
        );
        permission(
            r#"{"sessionId":"s","title":"Run?","subject":{"type":"command","command":"ls"},"options":[]}"#,
            r#"{"sessionId":"s","title":"Run?","subject":{"type":"command","command":"ls"},"toolCall":{"toolCallId":"req-7","title":"Run?","kind":"execute"},"options":[]}"#,
        );
        permission(
            r#"{"sessionId":"s","title":"Generic","options":[]}"#,
            r#"{"sessionId":"s","title":"Generic","toolCall":{"toolCallId":"req-7","title":"Generic","kind":"other"},"options":[]}"#,
        );
        permission(
            r#"{"sessionId":"s","title":"Other","subject":{"type":"url","url":"u"},"options":[]}"#,
            r#"{"sessionId":"s","title":"Other","subject":{"type":"url","url":"u"},"toolCall":{"toolCallId":"req-7","title":"Other","kind":"other"},"options":[]}"#,
        );
    }

    #[test]
    fn converts_mcp_servers_to_v2() {
        check(
            r#"{"name":"t3","command":"node","args":["a"],"env":[{"name":"A","value":"1"}],"_meta":{"x":1}}"#,
            r#"{"type":"stdio","name":"t3","command":"node","args":["a"],"env":[{"name":"A","value":"1"}],"_meta":{"x":1}}"#,
            to_v2_mcp_server,
        );
        check(
            r#"{"name":"n","command":"c"}"#,
            r#"{"type":"stdio","name":"n","command":"c"}"#,
            to_v2_mcp_server,
        );
        check(
            r#"{"type":"http","name":"h","url":"u","headers":[]}"#,
            r#"{"type":"http","name":"h","url":"u","headers":[]}"#,
            to_v2_mcp_server,
        );
    }

    #[test]
    fn builds_resume_and_fork_requests() {
        let replay = value(r#"{"type":"start"}"#);
        check(
            r#"{"sessionId":"s","cwd":"/w","mcpServers":[{"name":"n","command":"c"}],"_meta":{"a":1}}"#,
            r#"{"sessionId":"s","cwd":"/w","_meta":{"a":1},"mcpServers":[{"type":"stdio","name":"n","command":"c"}],"replayFrom":{"type":"start"}}"#,
            |request| to_v2_resume_request(request, Some(&replay)),
        );
        check(
            r#"{"cwd":"/w","sessionId":"s"}"#,
            r#"{"cwd":"/w","sessionId":"s"}"#,
            |request| to_v2_resume_request(request, None),
        );
        check(
            r#"{"sessionId":"s","cwd":"/w","mcpServers":[{"type":"http","name":"h","url":"u","headers":[]}]}"#,
            r#"{"sessionId":"s","cwd":"/w","mcpServers":[{"type":"http","name":"h","url":"u","headers":[]}]}"#,
            to_v2_fork_request,
        );
    }

    #[test]
    fn builds_initialize_requests() {
        check(
            r#"{"protocolVersion":1,"clientCapabilities":{"fs":{"readTextFile":true},"terminal":true,"auth":{"terminal":true},"elicitation":{"form":{}},"_meta":{"c":1}},"clientInfo":{"name":"t3-code","version":"9"},"_meta":{"r":1}}"#,
            r#"{"protocolVersion":2,"info":{"name":"t3-code","version":"9"},"capabilities":{"auth":{"terminal":{}},"elicitation":{"form":{}},"_meta":{"c":1}},"_meta":{"r":1}}"#,
            to_v2_initialize_request,
        );
        for input in [
            r#"{"protocolVersion":1}"#,
            r#"{"protocolVersion":1,"clientCapabilities":{"auth":{"terminal":false},"elicitation":null}}"#,
        ] {
            check(
                input,
                r#"{"protocolVersion":2,"info":{"name":"t3-code","version":"unknown"},"capabilities":{}}"#,
                to_v2_initialize_request,
            );
        }
        check(
            r#"{"protocolVersion":1,"clientCapabilities":{"terminal":true},"clientInfo":{"name":"t3-code","version":"9"}}"#,
            r#"{"protocolVersion":2,"info":{"name":"t3-code","version":"9"},"capabilities":{},"clientCapabilities":{"terminal":true},"clientInfo":{"name":"t3-code","version":"9"}}"#,
            to_negotiating_initialize_request,
        );
        check(
            r#"{"protocolVersion":1}"#,
            r#"{"protocolVersion":2,"info":{"name":"t3-code","version":"unknown"},"capabilities":{},"clientCapabilities":{}}"#,
            to_negotiating_initialize_request,
        );
    }

    #[test]
    fn detects_v2_initialize_responses_by_info() {
        assert!(is_v2_initialize_response(&value(
            r#"{"protocolVersion":2,"info":{}}"#
        )));
        assert!(!is_v2_initialize_response(&value(
            r#"{"protocolVersion":1,"agentInfo":{}}"#
        )));
    }
}
