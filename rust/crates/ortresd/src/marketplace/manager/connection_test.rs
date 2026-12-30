#![allow(dead_code)]

//! The connection tests of `apps/server/src/marketplace/MarketplaceManager.ts`: an integration's
//! account, and the handshake with an MCP server over stdio or HTTP.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_provider::node_child_process::{ChildCommand, Exit, spawn_child};
use ortres_shared::js_text::js_trim;
use ortres_shared::windows_system::windows_system32_path;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

const PROTOCOL_VERSION: &str = "2024-11-05";
const INTEGRATION_TIMEOUT: Duration = Duration::from_millis(12_000);
const MCP_TIMEOUT: Duration = Duration::from_millis(20_000);

pub struct HttpRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    pub timeout: Duration,
}

pub struct HttpReply {
    pub status: u16,
    pub content_type: String,
    /// `None` when the body could not be read to its end.
    pub body: Option<String>,
}

/// `fetch`; `None` when the server could not be reached.
pub type Fetch = Arc<dyn Fn(HttpRequest) -> BoxFuture<'static, Option<HttpReply>> + Send + Sync>;

pub fn fetch() -> Fetch {
    // Node's `fetch` reads no proxy settings, follows 20 redirects and names itself.
    let client = ortres_provider::outbound_client::trusting(reqwest::Client::builder())
        .no_proxy()
        .redirect(reqwest::redirect::Policy::limited(20))
        .user_agent("node")
        .build();
    Arc::new(move |request| {
        let client = client.as_ref().ok().cloned();
        Box::pin(async move { send(&client?, request).await })
    })
}

async fn send(client: &reqwest::Client, request: HttpRequest) -> Option<HttpReply> {
    let method = reqwest::Method::from_bytes(request.method.as_bytes()).ok()?;
    let mut builder = client.request(method, &request.url);
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    if let Some(body) = request.body {
        builder = builder.body(body);
    }
    let deadline = tokio::time::Instant::now() + request.timeout;
    let response = tokio::time::timeout_at(deadline, builder.send());
    let response = response.await.ok()?.ok()?;
    let status = response.status().as_u16();
    let content_type = (response.headers().get(reqwest::header::CONTENT_TYPE))
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = tokio::time::timeout_at(deadline, response.bytes()).await;
    let body = body.ok().and_then(Result::ok).map(|bytes| {
        let text = String::from_utf8_lossy(&bytes);
        text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned()
    });
    Some(HttpReply {
        status,
        content_type,
        body,
    })
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    let field = js_trim(value.get(key)?.as_str()?);
    (!field.is_empty()).then(|| field.to_owned())
}

async fn fetch_json(fetch: &Fetch, request: HttpRequest) -> Result<(u16, Value), String> {
    let reply = (fetch(request).await).ok_or("The provider could not be reached.")?;
    let body = (reply.body)
        .and_then(|body| serde_json::from_str(&body).ok())
        .unwrap_or_default();
    Ok((reply.status, body))
}

fn require_ok(status: u16, body: &Value, provider: &str) -> Result<(), String> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    let detail = string_field(body, "message").or_else(|| string_field(body, "error_description"));
    Err(match detail {
        None => format!("{provider} rejected the credential (HTTP {status})."),
        Some(detail) => format!("{provider} rejected the credential: {detail}"),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationCheck {
    pub account_label: String,
    pub message: Option<String>,
}

struct Provider {
    name: &'static str,
    request: HttpRequest,
    account: fn(&Value) -> Result<String, String>,
}

fn at_name(body: &Value, key: &str, missing: &str) -> Result<String, String> {
    string_field(body, key)
        .map(|name| format!("@{name}"))
        .ok_or_else(|| missing.to_owned())
}

fn slack_account(body: &Value) -> Result<String, String> {
    if body.get("ok") != Some(&Value::Bool(true)) {
        return Err(string_field(body, "error")
            .unwrap_or_else(|| "Slack rejected the bot token.".to_owned()));
    }
    let user = string_field(body, "user").map(|user| format!("@{user}"));
    let labels: Vec<_> = string_field(body, "team").into_iter().chain(user).collect();
    if labels.is_empty() {
        return Err("Slack did not return a workspace.".to_owned());
    }
    Ok(labels.join(" · "))
}

fn telegram_account(body: &Value) -> Result<String, String> {
    if body.get("ok") != Some(&Value::Bool(true)) {
        return Err("Telegram rejected the bot token.".to_owned());
    }
    let bot = &body["result"];
    string_field(bot, "username")
        .map(|username| format!("@{username}"))
        .or_else(|| string_field(bot, "first_name"))
        .ok_or_else(|| "Telegram did not return a bot identity.".to_owned())
}

fn notion_account(body: &Value) -> Result<String, String> {
    Ok(string_field(body, "name")
        .or_else(|| string_field(body, "type"))
        .unwrap_or_else(|| "Notion integration".to_owned()))
}

fn linear_account(body: &Value) -> Result<String, String> {
    let viewer = &body["data"]["viewer"];
    string_field(viewer, "name")
        .or_else(|| string_field(viewer, "email"))
        .ok_or_else(|| "Linear did not return a viewer identity.".to_owned())
}

fn request(
    method: &'static str,
    url: impl Into<String>,
    headers: &[(&str, &str)],
    body: Option<String>,
) -> HttpRequest {
    HttpRequest {
        method,
        url: url.into(),
        headers: (headers.iter())
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        body,
        timeout: INTEGRATION_TIMEOUT,
    }
}

fn provider(item_id: &str, token: &str) -> Option<Provider> {
    let bearer = format!("Bearer {token}");
    Some(match item_id {
        "integration:github" => Provider {
            name: "GitHub",
            request: request(
                "GET",
                "https://api.github.com/user",
                &[
                    ("Accept", "application/vnd.github+json"),
                    ("Authorization", &bearer),
                    ("User-Agent", "Ortres-Marketplace"),
                    ("X-GitHub-Api-Version", "2022-11-28"),
                ],
                None,
            ),
            account: |body| at_name(body, "login", "GitHub did not return an account identity."),
        },
        "integration:gitlab" => Provider {
            name: "GitLab",
            request: request(
                "GET",
                "https://gitlab.com/api/v4/user",
                &[("PRIVATE-TOKEN", token), ("Accept", "application/json")],
                None,
            ),
            account: |body| {
                at_name(
                    body,
                    "username",
                    "GitLab did not return an account identity.",
                )
            },
        },
        "integration:slack" => Provider {
            name: "Slack",
            request: request(
                "POST",
                "https://slack.com/api/auth.test",
                &[
                    ("Authorization", &bearer),
                    ("Content-Type", "application/x-www-form-urlencoded"),
                ],
                None,
            ),
            account: slack_account,
        },
        "integration:discord" => Provider {
            name: "Discord",
            request: request(
                "GET",
                "https://discord.com/api/v10/users/@me",
                &[
                    ("Authorization", &format!("Bot {token}")),
                    ("Accept", "application/json"),
                ],
                None,
            ),
            account: |body| at_name(body, "username", "Discord did not return a bot identity."),
        },
        "integration:telegram" => Provider {
            name: "Telegram",
            request: request(
                "GET",
                format!(
                    "https://api.telegram.org/bot{}/getMe",
                    encode_uri_component(token)
                ),
                &[("Accept", "application/json")],
                None,
            ),
            account: telegram_account,
        },
        "integration:notion" => Provider {
            name: "Notion",
            request: request(
                "GET",
                "https://api.notion.com/v1/users/me",
                &[
                    ("Authorization", &bearer),
                    ("Notion-Version", "2022-06-28"),
                    ("Accept", "application/json"),
                ],
                None,
            ),
            account: notion_account,
        },
        "integration:linear" => Provider {
            name: "Linear",
            request: request(
                "POST",
                "https://api.linear.app/graphql",
                &[
                    ("Authorization", token),
                    ("Content-Type", "application/json"),
                    ("Accept", "application/json"),
                ],
                Some(
                    json!({ "query": "query MarketplaceViewer { viewer { name email } }" })
                        .to_string(),
                ),
            ),
            account: linear_account,
        },
        _ => return None,
    })
}

/// `testIntegration`.
pub async fn test_integration(
    fetch: &Fetch,
    item_id: &str,
    token: &str,
) -> Result<IntegrationCheck, String> {
    let provider =
        provider(item_id, token).ok_or("This integration does not have a connection test yet.")?;
    let (status, body) = fetch_json(fetch, provider.request).await?;
    require_ok(status, &body, provider.name)?;
    Ok(IntegrationCheck {
        account_label: (provider.account)(&body)?,
        message: Some(format!("Connected to {}.", provider.name)),
    })
}

/// A JSON-RPC reply with a number for its id.
struct RpcReply<'a> {
    id: f64,
    result: Option<&'a Value>,
    failed: bool,
}

/// `parseMcpResponse`.
fn parse_mcp_response(message: &Value) -> Option<RpcReply<'_>> {
    Some(RpcReply {
        id: message.get("id")?.as_f64()?,
        result: message.get("result"),
        failed: message.get("error").is_some(),
    })
}

/// `decodeTools`.
fn decode_tools(result: Option<&Value>) -> Vec<Value> {
    let tools = result.and_then(|result| result.get("tools")?.as_array());
    (tools.into_iter().flatten())
        .filter_map(|tool| {
            Some(json!({
                "name": string_field(tool, "name")?,
                "description": string_field(tool, "description"),
            }))
        })
        .collect()
}

/// `quoteForCmd`.
fn quote_for_cmd(argument: &str) -> Result<String, String> {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_@./:=+-".contains(&byte);
    if !argument.is_empty() && argument.bytes().all(plain) {
        return Ok(argument.to_owned());
    }
    if argument.contains(['"', '%', '^', '&', '|', '<', '>', '!', '\r', '\n']) {
        return Err("The MCP server command has an argument cmd.exe can't pass safely.".to_owned());
    }
    Ok(format!("\"{argument}\""))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdioSpawnCommand {
    pub file: String,
    pub args: Vec<String>,
    pub verbatim: bool,
}

/// The `cmd.exe` source `npx` and `npm` need on Windows, where they are `.cmd` files.
fn cmd_line(windows: bool, command: &str, args: &[String]) -> Result<Option<String>, String> {
    if !windows || !matches!(command, "npx" | "npm") {
        return Ok(None);
    }
    let words = std::iter::once(format!("{command}.cmd")).chain(args.iter().cloned());
    let words = words
        .map(|word| quote_for_cmd(&word))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(words.join(" ")))
}

/// `stdioSpawnCommand`.
pub fn stdio_spawn_command(
    windows: bool,
    command: &str,
    args: &[String],
) -> Result<StdioSpawnCommand, String> {
    let Some(line) = cmd_line(windows, command, args)? else {
        return Ok(StdioSpawnCommand {
            file: command.to_owned(),
            args: args.to_vec(),
            verbatim: false,
        });
    };
    Ok(StdioSpawnCommand {
        file: windows_system32_path(&|name| std::env::var(name).ok(), "cmd.exe"),
        args: ["/d", "/s", "/c"]
            .map(str::to_owned)
            .into_iter()
            .chain([format!("\"{line}\"")])
            .collect(),
        verbatim: true,
    })
}

fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "ortres-marketplace", "version": "1.0.0" },
        },
    })
}

/// `runStdioHandshake`.
pub async fn run_stdio_handshake(
    command: &str,
    args: &[String],
    env: Vec<(String, String)>,
) -> Result<Vec<Value>, String> {
    let line = cmd_line(cfg!(windows), command, args)?;
    let spawned = spawn_child(&ChildCommand {
        shell: line.is_some(),
        args: if line.is_some() {
            Vec::new()
        } else {
            args.to_vec()
        },
        command: line.unwrap_or_else(|| command.to_owned()),
        env: Some(env),
        extend_env: true,
        force_kill_after: Some(Duration::from_secs(1)),
        ..ChildCommand::default()
    });
    let mut child =
        spawned.map_err(|_| "The MCP server command could not be started.".to_owned())?;
    let (Some(stdin), Some(stdout)) = (child.scope.take_stdin(), child.stdout.take()) else {
        return Err("The MCP server command could not be started.".to_owned());
    };
    let converse = converse(stdin, stdout, child.scope.exit_code());
    let outcome = tokio::time::timeout(MCP_TIMEOUT, converse).await;
    child.scope.close().await;
    outcome.unwrap_or_else(|_| {
        Err("The MCP server did not answer the connection test in time.".to_owned())
    })
}

async fn write_message(stdin: &mut (impl AsyncWrite + Unpin), message: &Value) {
    // A server that stopped reading also exits, which ends the test.
    let _ = stdin.write_all(format!("{message}\n").as_bytes()).await;
    let _ = stdin.flush().await;
}

/// Asks for the tools; `exit` is the server's end.
pub(super) async fn converse(
    mut stdin: impl AsyncWrite + Unpin,
    stdout: impl AsyncRead + Unpin,
    exit: impl Future<Output = Exit>,
) -> Result<Vec<Value>, String> {
    let mut stdout = BufReader::new(stdout);
    tokio::pin!(exit);
    write_message(&mut stdin, &initialize()).await;
    let mut line = Vec::new();
    loop {
        let read = tokio::select! {
            biased;
            read = stdout.read_until(b'\n', &mut line) => read,
            exit = &mut exit => return Err(exited(&exit)),
        };
        if !matches!(read, Ok(length) if length > 0) || line.last() != Some(&b'\n') {
            return Err(exited(&exit.await));
        }
        let message = serde_json::from_slice::<Value>(&line).ok();
        line.clear();
        let Some(reply) = message.as_ref().and_then(parse_mcp_response) else {
            continue;
        };
        if reply.id == 1.0 {
            if reply.failed {
                return Err("The MCP server rejected the initialize handshake.".to_owned());
            }
            let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
            write_message(&mut stdin, &initialized).await;
            let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} });
            write_message(&mut stdin, &list).await;
        } else if reply.id == 2.0 {
            if reply.failed {
                return Err("The MCP server did not expose a tool list.".to_owned());
            }
            return Ok(decode_tools(reply.result));
        }
    }
}

fn exited(exit: &Exit) -> String {
    // Windows reports exit codes unsigned.
    let code = (exit.as_ref()).map_or_else(|_| "?".to_owned(), |code| (*code as u32).to_string());
    format!("The MCP server exited before responding (code {code}).")
}

/// `mcpRequestHeaders`: a remote server's headers with `${KEY}` filled from the credentials; a
/// header missing one is left out.
pub fn mcp_request_headers(
    headers: Option<&Value>,
    credentials: &Map<String, Value>,
) -> Map<String, Value> {
    (headers.and_then(Value::as_object).into_iter().flatten())
        .filter_map(|(name, template)| {
            let filled = fill(template.as_str()?, credentials)?;
            Some((name.clone(), Value::String(filled)))
        })
        .collect()
}

fn fill(template: &str, credentials: &Map<String, Value>) -> Option<String> {
    let mut filled = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        let (before, after) = rest.split_at(start);
        filled.push_str(before);
        let key = (after[2..].split_once('}'))
            .map(|(key, _)| key)
            .filter(|key| {
                !key.is_empty()
                    && (key.bytes()).all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            });
        match key {
            Some(key) => {
                filled.push_str(credentials.get(key)?.as_str()?);
                rest = &after[key.len() + 3..];
            }
            None => {
                filled.push('$');
                rest = &after[1..];
            }
        }
    }
    filled.push_str(rest);
    Some(filled)
}

/// `postMcpHttp`: posts one JSON-RPC message and reads a JSON or Streamable HTTP SSE reply.
async fn post_mcp_http(
    fetch: &Fetch,
    url: &str,
    headers: &Map<String, Value>,
    body: &Value,
) -> Result<(u16, Option<Value>), String> {
    let set = |name: &str| {
        !["content-type", "accept"]
            .iter()
            .any(|own| name.eq_ignore_ascii_case(own))
    };
    let headers = (headers.iter())
        .filter(|(name, _)| set(name))
        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
        .chain([
            ("Content-Type".to_owned(), "application/json".to_owned()),
            (
                "Accept".to_owned(),
                "application/json, text/event-stream".to_owned(),
            ),
        ])
        .collect();
    let reply = fetch(HttpRequest {
        method: "POST",
        url: url.to_owned(),
        headers,
        body: Some(body.to_string()),
        timeout: MCP_TIMEOUT,
    });
    let reply = reply.await.ok_or("The provider could not be reached.")?;
    let message = reply.body.and_then(|body| {
        if reply.content_type.contains("text/event-stream") {
            read_event_stream(&body)
        } else {
            serde_json::from_str(&body).ok()
        }
    });
    Ok((reply.status, message))
}

/// Streamable HTTP wraps the JSON-RPC message in `data:` lines.
fn read_event_stream(body: &str) -> Option<Value> {
    let mut message = None;
    for line in body.split('\n') {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let parsed: Value = serde_json::from_str(js_trim(data)).ok()?;
        if parsed.is_object() || parsed.is_array() {
            let answers = parsed.get("id").is_some_and(Value::is_number);
            message = Some(parsed);
            if answers {
                break;
            }
        }
    }
    message
}

/// `runHttpInitialize`.
pub async fn run_http_initialize(
    fetch: &Fetch,
    url: &str,
    headers: &Map<String, Value>,
) -> Result<(), String> {
    let (status, message) = post_mcp_http(fetch, url, headers, &initialize()).await?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "The MCP server rejected the connection (HTTP {status})."
        ));
    }
    let answered = (message.as_ref().and_then(parse_mcp_response))
        .is_some_and(|reply| !reply.failed && reply.result.is_some());
    if answered {
        Ok(())
    } else {
        Err("The MCP server did not complete the initialize handshake.".to_owned())
    }
}

fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}
