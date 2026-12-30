//! Port of `apps/server/src/cli/auth.ts`, with the texts of `cliAuthFormat.ts`.

use ortres_shared::js_text::js_trim;
use ortres_shared::remote::set_pairing_token_on_url;
use reqwest::{Method, Url};
use serde_json::{Map, Value, json};

use super::Failure;
use super::home::{Home, Host, refuse_managed_policy};
use super::mtls;
use super::parse::Invocation;
use super::running_server::{Failed, change_state};
use super::sign_in::{SignIn, millis};
use crate::auth::cli_channel::CliCall;
use crate::auth::environment_auth::INTERNAL_ADMINISTRATIVE_BOOTSTRAP_SUBJECT;
use crate::auth::pairing_grant_store::stored_bootstrap_grant::AUTH_STANDARD_CLIENT_SCOPES;
use crate::without_node::options::DEFAULT_PORT;

/// Only what a change needs, in case it goes through a server.
const CHANGE_SCOPES: [&str; 1] = ["access:write"];

/// `authScopesFlag`: each one once, or the standard set.
pub fn scopes(invocation: &Invocation) -> Vec<String> {
    let mut scopes: Vec<String> = Vec::new();
    for scope in invocation.all("scope") {
        if !scopes.contains(scope) {
            scopes.push(scope.clone());
        }
    }
    if scopes.is_empty() {
        scopes.extend(AUTH_STANDARD_CLIENT_SCOPES.map(str::to_owned));
    }
    scopes
}

/// Only the Node server has a dev home.
fn refuse_dev_server(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    let variable = host.variable("VITE_DEV_SERVER_URL");
    if invocation.flag("dev-url").is_none() && variable.is_none_or(str::is_empty) {
        return Ok(());
    }
    Err(Failure::from(
        "Only the Node server works with a Vite dev server, so there is no sign-in to change here."
            .to_owned(),
    ))
}

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    refuse_dev_server(invocation, host)?;
    refuse_managed_policy().await?;
    let home = Home::find(host, invocation.flag("base-dir"))?;
    home.make_folders().await?;
    if invocation.path[1] == "mtls" {
        println!("{}", mtls::answer(invocation, host, &home).await?);
        return Ok(());
    }
    let sign_in = SignIn::open(&home, DEFAULT_PORT).await?;
    println!("{}", answer(invocation, &home, &sign_in).await?);
    Ok(())
}

/// What stdout shows, which ends with a line break of its own.
pub async fn answer(
    invocation: &Invocation,
    home: &Home,
    sign_in: &SignIn<'_>,
) -> Result<String, Failure> {
    let is_json = invocation.is_on("json");
    let text = |name: &str| invocation.flag(name).map(str::to_owned);
    match invocation.path[..] {
        ["auth", "pairing", "create"] => {
            let issued = sign_in.call(CliCall::CreatePairingLink {
                scopes: scopes(invocation),
                label: text("label"),
                ttl_ms: millis(invocation.duration("ttl")),
            });
            issued_pairing_link(&issued.await?, invocation.flag("base-url"), is_json)
        }
        ["auth", "pairing", "list"] => {
            let links = sign_in.call(CliCall::ListPairingLinks {
                exclude_subjects: Some(vec![INTERNAL_ADMINISTRATIVE_BOOTSTRAP_SUBJECT.to_owned()]),
            });
            let links = links.await?;
            Ok(pairing_links(&links, is_json))
        }
        ["auth", "session", "issue"] => {
            let issued = sign_in.call(CliCall::IssueSession {
                scopes: scopes(invocation),
                subject: text("subject"),
                label: text("label"),
                ttl_ms: millis(invocation.duration("ttl")),
            });
            let is_token_only = invocation.is_on("token-only");
            Ok(issued_session(&issued.await?, is_json, is_token_only))
        }
        ["auth", "session", "list"] => {
            let sessions = sign_in.call(CliCall::ListSessions).await?;
            Ok(session_list(&sessions, is_json))
        }
        ["auth", "pairing", "revoke"] => {
            let id = js_trim(invocation.argument(0));
            let call = CliCall::RevokePairingLink { id: id.to_owned() };
            let body = json!({ "id": id });
            let route = ("/api/auth/pairing-links/revoke", body, "revoked");
            Ok(if change(home, sign_in, route, call).await? {
                format!("Revoked pairing credential {id}.\n")
            } else {
                format!("No active pairing credential found for {id}.\n")
            })
        }
        ["auth", "session", "revoke"] => {
            let id = js_trim(invocation.argument(0));
            let call = CliCall::RevokeClient {
                session_id: id.to_owned(),
            };
            let body = json!({ "sessionId": id });
            let route = ("/api/auth/clients/revoke", body, "revoked");
            Ok(if change(home, sign_in, route, call).await? {
                format!("Revoked session {id}.\n")
            } else {
                format!("No active session found for {id}.\n")
            })
        }
        ["auth", "connect-device", "list"] => {
            let links = CliCall::ListPairingLinks {
                exclude_subjects: None,
            };
            let links = sign_in.call(links).await?;
            let waiting = links.as_array().into_iter().flatten();
            let waiting = waiting.filter_map(|link| link.get("connectDeviceRequest").cloned());
            let trusted = sign_in.call(CliCall::ListConnectDevices).await?;
            Ok(connect_devices(waiting.collect(), trusted, is_json))
        }
        ["auth", "connect-device", "approve"] => {
            let code = invocation.argument(0);
            let waiting = sign_in.call(CliCall::ConnectRequestsShowingCode {
                verification_code: code.to_owned(),
            });
            let waiting = waiting.await?;
            // Two waiting devices that share a code are ambiguous; approve neither.
            let is_approved = match waiting.as_array().map(Vec::as_slice) {
                Some([Value::String(id)]) => {
                    let call = CliCall::ApproveConnectDevice {
                        pairing_link_id: id.clone(),
                    };
                    let body = json!({ "pairingLinkId": id });
                    let route = ("/api/auth/connect-devices/approve", body, "approved");
                    change(home, sign_in, route, call).await?
                }
                _ => false,
            };
            Ok(if is_approved {
                format!("Approved {code}. The device connects on its next try.\n")
            } else {
                format!("No device waiting for approval shows {code}.\n")
            })
        }
        ["auth", "connect-device", "revoke"] => {
            let code = invocation.argument(0);
            let devices = sign_in.call(CliCall::ConnectDevicesShowingCode {
                verification_code: code.to_owned(),
            });
            let devices = devices.await?;
            let device = match devices.as_array().map_or(&[][..], Vec::as_slice) {
                [] => return Ok(format!("No trusted device shows {code}.\n")),
                [device] => device,
                _ => {
                    return Ok(format!(
                        "More than one trusted device shows {code}; revoke it from a client.\n"
                    ));
                }
            };
            let thumbprint = field(device, "proofKeyThumbprint");
            let call = CliCall::RevokeConnectDevice {
                proof_key_thumbprint: thumbprint.to_owned(),
            };
            let body = json!({ "proofKeyThumbprint": thumbprint });
            let route = ("/api/auth/connect-devices/revoke", body, "revoked");
            change(home, sign_in, route, call).await?;
            Ok(format!(
                "Revoked {code}. If approval for new devices is off, it can connect again on its own.\n"
            ))
        }
        _ => Err(Failure::from("This command is not here.".to_owned())),
    }
}

/// Through the server that runs, which also closes the connections of what is revoked.
async fn change(
    home: &Home,
    sign_in: &SignIn<'_>,
    (path, body, done): (&str, Value, &str),
    call: CliCall,
) -> Result<bool, Failure> {
    change_state(
        home,
        sign_in,
        &CHANGE_SCOPES,
        async |server| {
            let reply = server.send(Method::POST, path, Some(&body)).await?;
            reply[done].as_bool().ok_or(Failed::Unanswered)
        },
        async || Ok(sign_in.call(call).await? == Value::Bool(true)),
    )
    .await
}

fn field<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name].as_str().unwrap_or_default()
}

fn words(value: &Value) -> String {
    let words = value.as_array().into_iter().flatten();
    let words: Vec<_> = words.filter_map(Value::as_str).collect();
    words.join(" ")
}

/// `JSON.stringify(value, null, 2)` and a line break.
pub fn json_text(value: &Value) -> String {
    format!("{value:#}\n")
}

fn label(value: &Value) -> Option<&str> {
    value["label"].as_str().filter(|label| !label.is_empty())
}

fn blocks(blocks: Vec<String>) -> String {
    format!("{}\n", blocks.join("\n\n"))
}

/// `formatClientMetadata`.
fn client(client: &Value) -> String {
    let details = ["label", "deviceType", "os", "browser", "ipAddress"].map(|name| {
        let is_known =
            |text: &&str| !text.is_empty() && !(name == "deviceType" && *text == "unknown");
        client[name].as_str().filter(is_known)
    });
    let details: Vec<_> = details.into_iter().flatten().collect();
    if details.is_empty() {
        "unlabeled client".to_owned()
    } else {
        details.join(" | ")
    }
}

/// `formatConnectDeviceList`.
pub fn connect_devices(waiting: Vec<Value>, trusted: Value, is_json: bool) -> String {
    if is_json {
        return json_text(&json!({ "waiting": waiting, "trusted": trusted }));
    }
    let trusted = trusted.as_array().map_or(&[][..], Vec::as_slice);
    let title = |is_empty: bool, none: &str, some: &str| {
        let title = if is_empty { none } else { some };
        title.to_owned()
    };
    let shown = |device: &Value| {
        let code = field(device, "verificationCode");
        format!("  {code}  {}", client(&device["client"]))
    };
    let mut lines = vec![title(
        waiting.is_empty(),
        "No devices are waiting for approval.",
        "Waiting for approval:",
    )];
    lines.extend(waiting.iter().map(shown));
    lines.push(String::new());
    lines.push(title(
        trusted.is_empty(),
        "No trusted Ortres Connect devices.",
        "Trusted:",
    ));
    lines.extend(
        trusted
            .iter()
            .map(|device| format!("{}  since {}", shown(device), field(device, "approvedAt"))),
    );
    format!("{}\n", lines.join("\n"))
}

/// `/pair` of the server at `base_url`, which keeps nothing else of it.
fn pair_url(base_url: &str, credential: &str) -> Result<String, Failure> {
    let url = Url::parse(base_url).and_then(|base| base.join("/pair"));
    let url = url.map_err(|error| error.to_string())?;
    Ok(set_pairing_token_on_url(&url, credential).to_string())
}

fn issued_pairing_link(
    issued: &Value,
    base_url: Option<&str>,
    is_json: bool,
) -> Result<String, Failure> {
    let credential = field(issued, "credential");
    let base_url = base_url.filter(|url| !url.is_empty());
    let url = base_url.map(|url| pair_url(url, credential)).transpose()?;
    if is_json {
        let mut shown = Map::new();
        shown.insert("id".to_owned(), issued["id"].clone());
        shown.insert("credential".to_owned(), issued["credential"].clone());
        if let Some(label) = label(issued) {
            shown.insert("label".to_owned(), json!(label));
        }
        shown.insert("scopes".to_owned(), issued["scopes"].clone());
        shown.insert("expiresAt".to_owned(), issued["expiresAt"].clone());
        if let Some(url) = url {
            shown.insert("pairUrl".to_owned(), json!(url));
        }
        return Ok(json_text(&Value::Object(shown)));
    }
    let mut lines = vec![
        format!("Issued client pairing token {}.", field(issued, "id")),
        format!("Token: {credential}"),
    ];
    lines.extend(url.map(|url| format!("Pair URL: {url}")));
    lines.push(format!("Expires at: {}", field(issued, "expiresAt")));
    Ok(format!("{}\n", lines.join("\n")))
}

fn pairing_links(links: &Value, is_json: bool) -> String {
    let links = links.as_array().map_or(&[][..], Vec::as_slice);
    let scopes = |link: &Value| link.get("permissions").unwrap_or(&link["scopes"]).clone();
    if is_json {
        let shown = links.iter().map(|link| {
            let mut shown = Map::new();
            shown.insert("id".to_owned(), link["id"].clone());
            if let Some(label) = label(link) {
                shown.insert("label".to_owned(), json!(label));
            }
            shown.insert("scopes".to_owned(), scopes(link));
            shown.insert("createdAt".to_owned(), link["createdAt"].clone());
            shown.insert("expiresAt".to_owned(), link["expiresAt"].clone());
            Value::Object(shown)
        });
        return json_text(&Value::Array(shown.collect()));
    }
    if links.is_empty() {
        return "No active pairing credentials.\n".to_owned();
    }
    let shown = links.iter().map(|link| {
        let label = label(link).map_or_else(String::new, |label| format!(" ({label})"));
        [
            format!("{}{label}", field(link, "id")),
            format!("  scopes: {}", words(&scopes(link))),
            format!("  created: {}", field(link, "createdAt")),
            format!("  expires: {}", field(link, "expiresAt")),
        ]
        .join("\n")
    });
    blocks(shown.collect())
}

fn picked(value: &Value, names: &[&str]) -> Value {
    let fields = names
        .iter()
        .map(|name| ((*name).to_owned(), value[*name].clone()));
    Value::Object(fields.collect())
}

fn issued_session(issued: &Value, is_json: bool, is_token_only: bool) -> String {
    let token = field(issued, "token");
    if is_token_only {
        return format!("{token}\n");
    }
    if is_json {
        return json_text(&picked(
            issued,
            &[
                "sessionId",
                "token",
                "method",
                "scopes",
                "subject",
                "client",
                "expiresAt",
            ],
        ));
    }
    let lines = [
        format!("Issued bearer access token {}.", field(issued, "sessionId")),
        format!("Scopes: {}", words(&issued["scopes"])),
        format!("Token: {token}"),
        format!("Subject: {}", field(issued, "subject")),
        format!("Client: {}", client(&issued["client"])),
        format!("Expires at: {}", field(issued, "expiresAt")),
    ];
    format!("{}\n", lines.join("\n"))
}

fn session_list(sessions: &Value, is_json: bool) -> String {
    let sessions = sessions.as_array().map_or(&[][..], Vec::as_slice);
    if is_json {
        let names = [
            "sessionId",
            "method",
            "scopes",
            "subject",
            "client",
            "connected",
            "issuedAt",
            "expiresAt",
            "lastConnectedAt",
        ];
        let shown = sessions.iter().map(|session| picked(session, &names));
        return json_text(&Value::Array(shown.collect()));
    }
    if sessions.is_empty() {
        return "No active sessions.\n".to_owned();
    }
    let shown = sessions.iter().map(|session| {
        let connected = if session["connected"] == true {
            " connected"
        } else {
            ""
        };
        [
            format!("{}{connected}", field(session, "sessionId")),
            format!("  scopes: {}", words(&session["scopes"])),
            format!("  method: {}", field(session, "method")),
            format!("  subject: {}", field(session, "subject")),
            format!("  client: {}", client(&session["client"])),
            format!("  issued: {}", field(session, "issuedAt")),
            format!(
                "  last connected: {}",
                session["lastConnectedAt"].as_str().unwrap_or("never")
            ),
            format!("  expires: {}", field(session, "expiresAt")),
        ]
        .join("\n")
    });
    blocks(shown.collect())
}
