//! What `/mcp` says of a call that no tool here took, on a server without Node. Nothing is written
//! by then ([`ToolOutcome::ToNode`]), so such a call can also run once more with its arguments as
//! Node decodes them.

use axum::http::StatusCode;
use ortres_shared::js_json::stringify;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::mcp_invocation_context::{McpInvocationScope, OrchestratorMcpFailure};
use super::mcp_tool_access::{linked_environments_off, links_unavailable};
use super::messages::{INVALID_PARAMS, METHOD_NOT_FOUND, PROTOCOL_VERSION};
use super::tool_handler::ToolOutcome;
use super::tool_listing::AdvertisedTool;
use crate::environment_theme::is_environment_theme_id;

/// Optional arguments whose `null` says something: it clears or resets. The listed schema of a tool
/// does not show it.
const NULL_SAYS_SOMETHING: [&str; 7] = [
    "beforeRunId",
    "defaultModelSelection",
    "defaultThreadEnvMode",
    "faviconPath",
    "maxDeliveryAgeMinutes",
    "projectIcon",
    "signature",
];
/// Optional arguments that may be left out but not be `null`.
const NEVER_NULL: [&str; 6] = [
    "backgroundActivity",
    "enableProviderUpdateChecks",
    "newWorktreesStartFromOrigin",
    "sourceControlWritingStyle",
    "theme",
    "themeId",
];
const THEME_ID: &str = "^(?!(?:system|light|dark)$)[a-z0-9](?:[a-z0-9-]{0,47})$";
const THEME_COLOR: &str = "^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6})$";
const TRIMMED: &str = "^\\S[\\s\\S]*\\S$|^\\S$|^$";
const THREAD_SEARCH_QUERY_MAX_LENGTH: u64 = 200;
const INVALID_REQUEST: i32 = -32600;
const PARSE_ERROR: i32 = -32700;
const UNSUPPORTED_VERSION: i32 = -32022;
const STATELESS_VERSION: &str = "2026-07-28";
const RESOURCE_NOT_FOUND: i32 = -32002;
const LOG_LEVELS: [&str; 8] = [
    "debug",
    "info",
    "notice",
    "warning",
    "error",
    "critical",
    "alert",
    "emergency",
];

pub fn input_schema(tool: &AdvertisedTool) -> Option<Value> {
    let mut entry: Value = serde_json::from_str(&tool.entry).ok()?;
    let mut schema = entry.get_mut("inputSchema")?.take();
    listed_constraints(tool.listed.name.as_str(), &mut schema);
    Some(schema)
}

/// Constraints of the tool's codec that the listed JSON schema leaves out: a string that keeps
/// its spaces is only `type: string` there, and a filter on a trimmed string is dropped.
fn listed_constraints(tool: &str, schema: &mut Value) {
    match tool {
        "t3_thread_search" => {
            let query = &mut schema["properties"]["query"];
            query["minLength"] = json!(2);
            query["maxLength"] = json!(THREAD_SEARCH_QUERY_MAX_LENGTH);
        }
        "t3_theme_read" | "t3_theme_set" => {
            let fields = schema["properties"]
                .get_mut("theme")
                .and_then(|theme| theme.get_mut("properties"))
                .and_then(Value::as_object_mut);
            if let Some(fields) = fields {
                for field in ["canvas", "accent"] {
                    if let Some(color) = fields.get_mut(field) {
                        color["pattern"] = json!(THEME_COLOR);
                    }
                }
                if let Some(colors) = fields.get_mut("colors") {
                    colors["propertyNames"] = json!({ "pattern": "^[a-zA-Z][a-zA-Z0-9]{0,63}$" });
                }
            }
        }
        "t3_worktree_list" => {
            schema["properties"]["limit"]["x-separate-bounds"] = json!(true);
        }
        "t3_task_list" => {
            for field in ["assignedAgent", "teamId"] {
                mark_trimmed(schema, &["properties", field]);
            }
        }
        "t3_task_create" => {
            for field in [
                "title",
                "teamId",
                "assignedAgent",
                "expectedOutput",
                "timezone",
            ] {
                mark_trimmed(schema, &["properties", field]);
            }
            mark_item_strings(schema, &["properties", "dependencies"]);
            mark_criterion_label(schema, &["properties", "criteria"]);
        }
        "t3_task_claim" => mark_trimmed(schema, &["properties", "teamId"]),
        "t3_task_add_update" => {
            mark_trimmed(schema, &["properties", "message"]);
            for field in ["label", "path", "url"] {
                mark_trimmed(schema, &["properties", "artifact", "properties", field]);
            }
        }
        "list_issues" => mark_trimmed(schema, &["properties", "query"]),
        "read_issue" | "comment_on_issue" | "link_issue" | "unlink_issue" => {
            for field in ["url", "key"] {
                mark_trimmed(schema, &["properties", field]);
            }
        }
        "create_issue" => {
            for field in ["scope", "title"] {
                mark_trimmed(schema, &["properties", field]);
            }
            for field in ["labels", "assignees"] {
                mark_item_strings(schema, &["properties", field]);
            }
        }
        "set_issue_state" => {
            for field in ["url", "key", "state"] {
                mark_trimmed(schema, &["properties", field]);
            }
        }
        _ => {}
    }
}

fn value_at_mut<'a>(schema: &'a mut Value, path: &[&str]) -> Option<&'a mut Value> {
    let mut current = schema;
    for key in path {
        current = current.as_object_mut()?.get_mut(*key)?;
    }
    Some(current)
}

fn mark_trimmed(schema: &mut Value, path: &[&str]) {
    if let Some(value) = value_at_mut(schema, path)
        && let Some(object) = value.as_object_mut()
    {
        object.insert("pattern".to_owned(), json!(TRIMMED));
    }
}

fn mark_item_strings(schema: &mut Value, path: &[&str]) {
    let Some(items) = value_at_mut(schema, path).and_then(|value| value.get_mut("items")) else {
        return;
    };
    if items.get("anyOf").is_some() {
        if let Some(branches) = items.get_mut("anyOf").and_then(Value::as_array_mut) {
            for branch in branches {
                if branch["type"] == "string"
                    && let Some(object) = branch.as_object_mut()
                {
                    object.insert("pattern".to_owned(), json!(TRIMMED));
                }
            }
        }
    } else if let Some(object) = items.as_object_mut() {
        object.insert("pattern".to_owned(), json!(TRIMMED));
    }
}

fn mark_criterion_label(schema: &mut Value, path: &[&str]) {
    let Some(items) = value_at_mut(schema, path).and_then(|value| value.get_mut("items")) else {
        return;
    };
    if items.get("anyOf").is_some() {
        if let Some(branches) = items.get_mut("anyOf").and_then(Value::as_array_mut) {
            for branch in branches {
                mark_object_label(branch);
            }
        }
    } else {
        mark_object_label(items);
    }
}

fn mark_object_label(branch: &mut Value) {
    if branch["type"] == "object"
        && let Some(label) = branch
            .get_mut("properties")
            .and_then(|properties| properties.get_mut("label"))
        && let Some(object) = label.as_object_mut()
    {
        object.insert("pattern".to_owned(), json!(TRIMMED));
    }
}

/// The arguments as the tool's JSON codec decodes them: an optional one that is `null` is left out,
/// and an id has no spaces around it. `None` when that changes nothing.
pub fn as_decoded(schema: &Value, arguments: &Map<String, Value>) -> Option<Map<String, Value>> {
    let mut decoded = Value::Object(arguments.clone());
    decode(schema, &mut decoded);
    match decoded {
        Value::Object(decoded) if decoded != *arguments => Some(decoded),
        _ => None,
    }
}

fn is_id_name(name: &str) -> bool {
    name == "id" || name.ends_with("Id") || name.ends_with("Ids")
}

fn trims(schema: &Value) -> bool {
    schema["pattern"].as_str() == Some(TRIMMED)
}

fn decode(schema: &Value, value: &mut Value) {
    if let Some(branches) = schema["anyOf"].as_array() {
        if let Some(branch) = branches
            .iter()
            .find(|branch| branch["type"].is_string() && is_kind(branch, value))
        {
            decode(branch, value);
        }
        return;
    }
    if let Value::String(text) = value {
        if trims(schema) {
            *text = js_trim(text).to_owned();
        }
        return;
    }
    match value {
        Value::Object(fields) => {
            let none = Map::new();
            let properties = schema["properties"].as_object().unwrap_or(&none);
            fields.retain(|name, value| {
                !value.is_null()
                    || !properties.contains_key(name)
                    || !may_be_null(schema, name)
                    || NULL_SAYS_SOMETHING.contains(&name.as_str())
            });
            if schema
                .get("propertyNames")
                .is_some_and(|names| trims(names))
            {
                let old = std::mem::take(fields);
                for (name, value) in old {
                    fields.insert(js_trim(&name).to_owned(), value);
                }
            }
            let additional = schema
                .get("additionalProperties")
                .filter(|value| value.is_object());
            for (name, value) in fields {
                if is_id_name(name) {
                    trim(value);
                }
                let property = properties.get(name).or(additional);
                if let Some(property) = property {
                    decode(property, value);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                decode(&schema["items"], item);
            }
        }
        _ => {}
    }
}

fn trim(value: &mut Value) {
    match value {
        Value::String(text) => *text = js_trim(text).to_owned(),
        Value::Array(items) => items.iter_mut().for_each(trim),
        _ => {}
    }
}

fn may_be_null(schema: &Value, name: &str) -> bool {
    !is_required(schema, name) && !NEVER_NULL.contains(&name)
}

fn is_required(schema: &Value, name: &str) -> bool {
    let required = schema["required"].as_array();
    required.is_some_and(|required| required.iter().any(|known| known == name))
}

/// The first argument the tool's listed schema refuses, as Node words it: what is wrong, then where.
pub fn invalid_argument(schema: &Value, arguments: &Map<String, Value>) -> Option<String> {
    let mut path = Vec::new();
    let wrong = refusal(schema, &Value::Object(arguments.clone()), &mut path, false)?;
    let path: Option<Vec<String>> = path
        .iter()
        .map(|key| Some(format!("[{}]", stringify(key).ok()?)))
        .collect();
    Some(match path?.concat() {
        at if at.is_empty() => wrong,
        at => format!("{wrong}\n  at {at}"),
    })
}

fn refusal(schema: &Value, value: &Value, path: &mut Vec<Value>, optional: bool) -> Option<String> {
    if let Some(branches) = schema["anyOf"].as_array() {
        let takes = |branch: &Value| refusal(branch, value, &mut Vec::new(), false).is_none();
        if branches.iter().any(takes) {
            return None;
        }
        return match branches.iter().find(|branch| is_kind(branch, value)) {
            Some(branch) => refusal(branch, value, path, optional),
            None => {
                let kinds: Vec<&str> = branches
                    .iter()
                    .filter_map(|branch| branch["type"].as_str())
                    .collect();
                Some(expected(&kinds.join(" | "), optional))
            }
        };
    }
    if let Some(names) = schema["enum"].as_array() {
        let named: Vec<String> = names
            .iter()
            .filter_map(|name| stringify(name).ok())
            .collect();
        let null = optional && !value.is_string();
        return (!names.contains(value)).then(|| expected(&named.join(" | "), null));
    }
    match schema["type"].as_str() {
        Some("object") => {
            let Some(fields) = value.as_object() else {
                return Some(expected("object", optional));
            };
            fields_refusal(schema, fields, path)
        }
        Some("array") => {
            let Some(items) = value.as_array() else {
                return Some(expected("array", optional));
            };
            for (index, item) in items.iter().enumerate() {
                path.push(json!(index));
                if let Some(wrong) = refusal(&schema["items"], item, path, false) {
                    return Some(wrong);
                }
                path.pop();
            }
            length_refusal(schema, items.len(), "minItems", "maxItems")
        }
        Some("string") => {
            let Some(text) = value.as_str() else {
                return Some(expected("string", optional));
            };
            if let Some(pattern) = schema["pattern"].as_str() {
                if pattern == TRIMMED {
                    if js_trim(text) != text {
                        return Some(
                            "Expected a string with no leading or trailing whitespace".to_owned(),
                        );
                    }
                } else if regex::Regex::new(pattern)
                    .is_ok_and(|expression| !expression.is_match(text))
                {
                    return Some(format!("Expected a string matching the RegExp {pattern}"));
                }
            }
            let length = text.encode_utf16().count();
            length_refusal(schema, length, "minLength", "maxLength")
        }
        Some("boolean") => (!value.is_boolean()).then(|| expected("boolean", optional)),
        Some(kind @ ("number" | "integer")) => {
            let Some(number) = value.as_f64() else {
                return Some(expected("number", optional));
            };
            if kind == "integer" && number.fract() != 0.0 {
                return Some("Expected an integer".to_owned());
            }
            range_refusal(schema, number)
        }
        _ => None,
    }
}

fn is_kind(schema: &Value, value: &Value) -> bool {
    match schema["type"].as_str() {
        Some("object") => value.is_object(),
        Some("array") => value.is_array(),
        Some("string") => value.is_string(),
        Some("boolean") => value.is_boolean(),
        Some("number" | "integer") => value.is_number(),
        _ => false,
    }
}

fn expected(what: &str, optional: bool) -> String {
    let null = if optional { " | null" } else { "" };
    format!("Expected {what}{null}")
}

fn fields_refusal(
    schema: &Value,
    fields: &Map<String, Value>,
    path: &mut Vec<Value>,
) -> Option<String> {
    let none = Map::new();
    let properties = schema["properties"].as_object().unwrap_or(&none);
    let for_kind = schema["allOf"].as_array().into_iter().flatten();
    let for_kind = for_kind.filter(|rule| {
        let tests = rule["if"]["properties"].as_object();
        tests.is_some_and(|tests| {
            tests
                .iter()
                .all(|(name, test)| fields.get(name) == Some(&test["const"]))
        })
    });
    let schemas: Vec<&Value> = std::iter::once(schema).chain(for_kind).collect();
    let required = |name: &str| schemas.iter().any(|schema| is_required(schema, name));
    for (name, schema) in properties {
        path.push(json!(name));
        let wrong = match fields.get(name) {
            None if required(name) => Some("Missing key".to_owned()),
            None => None,
            Some(value) => {
                let nullable = !required(name) && !NEVER_NULL.contains(&name.as_str());
                if nullable && value.is_null() {
                    None
                } else {
                    refusal(schema, value, path, nullable).or_else(|| theme_refusal(name, value))
                }
            }
        };
        if wrong.is_some() {
            return wrong;
        }
        path.pop();
    }
    None
}

/// The listed schema has no pattern for it.
fn theme_refusal(name: &str, value: &Value) -> Option<String> {
    let id = value.as_str().filter(|_| name == "themeId")?;
    let refusal = || format!("Expected a string matching the RegExp {THEME_ID}");
    (!is_environment_theme_id(id)).then(refusal)
}

fn length_refusal(schema: &Value, length: usize, least: &str, most: &str) -> Option<String> {
    let limit = |key: &str| schema[key].as_u64().and_then(|at| usize::try_from(at).ok());
    if let Some(least) = limit(least).filter(|least| length < *least) {
        return Some(format!(
            "Expected a value with a length of at least {least}"
        ));
    }
    let most = limit(most).filter(|most| length > *most)?;
    Some(format!("Expected a value with a length of at most {most}"))
}

fn range_refusal(schema: &Value, number: f64) -> Option<String> {
    let bound = |key: &str| schema[key].as_f64().map(|at| (at, &schema[key]));
    let (least, most) = (bound("minimum"), bound("maximum"));
    let below = least.is_some_and(|(at, _)| number < at);
    let above = most.is_some_and(|(at, _)| number > at);
    if schema["x-separate-bounds"].as_bool() == Some(true) {
        if let Some((_, least)) = least.filter(|_| below) {
            return Some(format!("Expected a value greater than or equal to {least}"));
        }
        if let Some((_, most)) = most.filter(|_| above) {
            return Some(format!("Expected a value less than or equal to {most}"));
        }
    } else {
        match (least, most) {
            (Some((_, least)), Some((_, most))) if below || above => {
                return Some(format!("Expected a value between {least} and {most}"));
            }
            (Some((_, least)), _) if below => {
                return Some(format!("Expected a value greater than or equal to {least}"));
            }
            (_, Some((_, most))) if above => {
                return Some(format!("Expected a value less than or equal to {most}"));
            }
            _ => {}
        }
    }
    let (_, over) = bound("exclusiveMinimum").filter(|(at, _)| number <= *at)?;
    Some(format!("Expected a value greater than {over}"))
}

/// Whether the call names another environment, at any depth.
fn names_another(value: &Value, own: &str) -> bool {
    match value {
        Value::Object(fields) => fields.iter().any(|(name, value)| {
            let other = |id: &str| js_trim(id) != own;
            (name == "environmentId" && value.as_str().is_some_and(other))
                || names_another(value, own)
        }),
        Value::Array(items) => items.iter().any(|item| names_another(item, own)),
        _ => false,
    }
}

/// Which part of the server the call needed, for a call that this build cannot answer.
pub fn not_here(
    scope: &McpInvocationScope,
    tool: &str,
    arguments: &Map<String, Value>,
) -> ToolOutcome {
    let missing = |message: String| -> ToolOutcome {
        let code = "orchestration_error";
        OrchestratorMcpFailure { code, message }.into()
    };
    // Its own `environmentId` is the machine to link, which this server can do.
    let forwards = tool != "t3_environment_link" && tool != "t3_environment_unlink";
    if forwards && names_another(&Value::Object(arguments.clone()), &scope.environment_id) {
        if scope.linked_environments == Some(false) {
            return linked_environments_off().into();
        }
        return links_unavailable().into();
    }
    missing(format!(
        "{tool} could not run on this server: an argument has a value it cannot use, or a service it needs is not available. Nothing was changed. Check the arguments; a service can still be starting."
    ))
}

/// How the tools of `registerImageTool` and `registerPreviewSnapshot` in McpHttpServer.ts report
/// refused arguments: in a result of their own. `None` for any other tool.
pub fn image_refusal(tool: &str, refusal: &str) -> Option<ToolOutcome> {
    let of_toolkit = format!("Toolkit.{tool}.handle: {refusal}");
    let (operation, message, text) = match tool {
        "html_preview" => ("preview", of_toolkit.clone(), of_toolkit),
        "device_screenshot" => ("screenshot", refusal.to_owned(), refusal.to_owned()),
        "preview_snapshot" => {
            let text = format!("Preview snapshot failed: {refusal}");
            ("snapshot", refusal.to_owned(), text)
        }
        _ => return None,
    };
    Some(ToolOutcome::ContentError {
        content: json!([{ "type": "text", "text": text }]),
        structured: json!({
            "error": {
                "_tag": "AiError",
                "operation": operation,
                "failureCount": 1,
                "message": message,
            },
        }),
    })
}

/// The result, as JSON, or the error's code and message for a request that `messages` leaves to
/// Node. This server lists no prompt and no resource.
pub fn request_answer(body: &[u8]) -> Result<&'static str, (i32, String)> {
    let message: Value = serde_json::from_slice(body).unwrap_or_default();
    let params = &message["params"];
    let method = message["method"].as_str().unwrap_or_default();
    let named = |key: &str| params[key].as_str();
    let not_found = || Err((METHOD_NOT_FOUND, format!("Method not found: {method}")));
    let refusal = match method {
        "ping" => return Ok("{}"),
        "logging/setLevel" if named("level").is_some_and(|level| LOG_LEVELS.contains(&level)) => {
            return Ok("{}");
        }
        "resources/read" => named("uri").map(|uri| {
            let message = format!("Resource '{uri}' not found");
            (RESOURCE_NOT_FOUND, message)
        }),
        "resources/subscribe" | "resources/unsubscribe" => {
            let message = "Resource subscriptions are not supported";
            Some((METHOD_NOT_FOUND, message.to_owned()))
        }
        "prompts/get" => {
            named("name").map(|name| (INVALID_PARAMS, format!("Prompt '{name}' not found")))
        }
        "skills/get" | "skills/list" | "resources/directory/read" => return not_found(),
        _ => None,
    };
    Err(refusal.unwrap_or_else(|| (INVALID_PARAMS, "Invalid method parameters".to_owned())))
}

/// Whether [`request_answer`] says of a request with this method what Node says.
fn is_answered(method: &str) -> bool {
    matches!(
        method,
        "ping"
            | "logging/setLevel"
            | "resources/read"
            | "resources/subscribe"
            | "resources/unsubscribe"
            | "resources/directory/read"
            | "prompts/get"
            | "skills/get"
            | "skills/list"
    )
}

fn accepted(protocol_version: bool) -> BodyRefusal {
    BodyRefusal {
        status: StatusCode::ACCEPTED,
        body: String::new(),
        protocol_version,
    }
}

/// The HTTP status, body and whether Node's version header goes with it.
#[derive(Debug, PartialEq, Eq)]
pub struct BodyRefusal {
    pub status: StatusCode,
    pub body: String,
    pub protocol_version: bool,
}

fn error_response(status: StatusCode, id: Value, error: Value) -> BodyRefusal {
    BodyRefusal {
        status,
        body: json!({ "jsonrpc": "2.0", "id": id, "error": error }).to_string(),
        protocol_version: false,
    }
}

fn parse_refusal() -> BodyRefusal {
    error_response(
        StatusCode::OK,
        Value::Null,
        json!({ "code": PARSE_ERROR, "message": "Parse error", "_tag": "ParseError" }),
    )
}

fn unsupported_version(version: &str, id: Value) -> BodyRefusal {
    error_response(
        StatusCode::BAD_REQUEST,
        id,
        json!({
            "code": UNSUPPORTED_VERSION,
            "message": format!("Unsupported protocol version '{version}'"),
            "data": {
                "supported": [PROTOCOL_VERSION, STATELESS_VERSION],
                "requested": version,
            },
        }),
    )
}

fn missing_metadata(id: Value) -> BodyRefusal {
    error_response(
        StatusCode::BAD_REQUEST,
        id,
        json!({ "code": INVALID_PARAMS, "message": "Required request metadata is missing" }),
    )
}

fn invalid_initialize(id: Value) -> BodyRefusal {
    let mut refusal = error_response(
        StatusCode::OK,
        id,
        json!({ "code": INVALID_PARAMS, "message": "Invalid method parameters" }),
    );
    refusal.body.push('\n');
    refusal
}

fn answered_request(id: Value, answer: Result<&'static str, (i32, String)>) -> BodyRefusal {
    let response = match answer {
        Ok(result) => {
            let result = serde_json::from_str::<Value>(result).unwrap_or(Value::Null);
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    };
    let mut body = response.to_string();
    body.push('\n');
    BodyRefusal {
        status: StatusCode::OK,
        body,
        protocol_version: true,
    }
}

/// The status and the message for a body that is no single request or notification of the protocol
/// version this server takes.
pub fn body_refusal(version: Option<&str>, body: &[u8]) -> BodyRefusal {
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        if let Some(version) = version
            && version != PROTOCOL_VERSION
            && version != STATELESS_VERSION
        {
            return unsupported_version(version, Value::Null);
        }
        return parse_refusal();
    };
    let object = request.as_object();
    let id = object.and_then(|object| object.get("id"));
    let named = id.is_some_and(|id| id.is_string() || id.is_number());
    let echo = if named {
        id.cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let json_rpc = object
        .and_then(|object| object.get("jsonrpc"))
        .and_then(Value::as_str)
        == Some("2.0");
    let method = object
        .and_then(|object| object.get("method"))
        .and_then(Value::as_str);
    let initialize = json_rpc && method == Some("initialize");
    if !(initialize && named) {
        match version {
            Some(version) if version != PROTOCOL_VERSION && version != STATELESS_VERSION => {
                return unsupported_version(version, echo);
            }
            Some(version) if version == STATELESS_VERSION => return missing_metadata(echo),
            _ => {}
        }
    }
    if initialize {
        if named {
            return invalid_initialize(echo);
        }
        if id.is_none() {
            return accepted(false);
        }
    }
    if json_rpc && let Some(method) = method {
        // Nothing may answer a notification.
        if id.is_none() {
            return accepted(true);
        }
        if named && is_answered(method) {
            return answered_request(echo, request_answer(body));
        }
    }
    let message = format!(
        "This server cannot read this MCP request. Send one uncompressed JSON-RPC message per request, for protocol version {PROTOCOL_VERSION}."
    );
    error_response(
        StatusCode::BAD_REQUEST,
        echo,
        json!({ "code": INVALID_REQUEST, "message": message, "_tag": "InvalidRequest" }),
    )
}

#[cfg(test)]
#[path = "without_node_tests.rs"]
mod tests;
