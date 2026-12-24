#![allow(dead_code)]
//! Port of `packages/provider-opencode/src/server/status.ts` lines 1–308 (part 1).
//! Agents and catalog models stay JSON; a `cause` is the thrown error's message.

use serde_json::{Value, json};

use crate::provider_options::{
    DEFAULT_VARIANT_CHOICE_ID, ModelCapabilities, ProviderOptionChoice, ProviderOptionDescriptor,
    SelectProviderOptionDescriptor, SelectType,
};

pub fn open_code_presentation() -> Value {
    json!({ "displayName": "OpenCode", "showInteractionModeToggle": false })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeProbeError {
    pub cause: Option<String>,
    pub detail: String,
}

impl std::fmt::Display for OpenCodeProbeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for OpenCodeProbeError {}

fn normalize_probe_message(message: &str) -> Option<&str> {
    let trimmed = ortres_shared::js_text::js_trim(message);
    let generic = trimmed == "An error occurred in Effect.tryPromise"
        || trimmed == "An error occurred in Effect.try";
    (!trimmed.is_empty() && !generic).then_some(trimmed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbePhase {
    Version,
    Inventory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedProbeError {
    pub installed: bool,
    pub message: String,
    /// `authStatus: "unauthenticated"`.
    pub unauthenticated: bool,
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `(?:401|403)\b` at the start of `text`.
fn starts_with_auth_code(text: &str) -> bool {
    ["401", "403"].iter().any(|code| {
        text.strip_prefix(code)
            .is_some_and(|rest| !rest.starts_with(is_word))
    })
}

/// `(?:\s*[:=]\s*|\s+)(?:401|403)\b`.
fn separated_auth_code(text: &str) -> bool {
    let trimmed = text.trim_start();
    match trimmed.strip_prefix([':', '=']) {
        Some(value) => starts_with_auth_code(value.trim_start()),
        None => trimmed.len() < text.len() && starts_with_auth_code(trimmed),
    }
}

fn starts_with_status_rejection(text: &str) -> bool {
    if let Some(rest) = text.strip_prefix("status") {
        let spaced = rest.trim_start();
        let after_code = (spaced.len() < rest.len())
            .then(|| spaced.strip_prefix("code"))
            .flatten();
        return separated_auth_code(rest) || after_code.is_some_and(separated_auth_code);
    }
    let Some(mut rest) = text.strip_prefix("http") else {
        return false;
    };
    if let Some(version) = rest.strip_prefix('/') {
        let Some(minor) = version.strip_prefix(|c: char| c.is_ascii_digit()) else {
            return false;
        };
        rest = minor
            .strip_prefix('.')
            .and_then(|digits| digits.strip_prefix(|c: char| c.is_ascii_digit()))
            .unwrap_or(minor);
    }
    let code = rest.trim_start();
    code.len() < rest.len() && starts_with_auth_code(code)
}

// Bare auth-code digits can be part of the endpoint's port or path.
fn rejects_authentication(lower: &str) -> bool {
    let status = lower.char_indices().any(|(index, _)| {
        let starts_word = lower[..index]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace);
        starts_word && starts_with_status_rejection(&lower[index..])
    });
    status
        || lower
            .split(|c| !is_word(c))
            .any(|word| word == "unauthorized" || word == "forbidden")
}

pub fn format_open_code_probe_error(
    cause: Option<&str>,
    is_external_server: bool,
    phase: ProbePhase,
    server_url: &str,
) -> FormattedProbeError {
    let detail = cause.and_then(normalize_probe_message);
    let lower = detail.map(str::to_lowercase).unwrap_or_default();
    let has = |needle: &str| lower.contains(needle);
    let failed = |installed, message: String| FormattedProbeError {
        installed,
        message,
        unauthenticated: false,
    };

    if is_external_server {
        if rejects_authentication(&lower) {
            return FormattedProbeError {
                installed: true,
                unauthenticated: true,
                message:
                    "OpenCode server rejected authentication. Check the server URL and password."
                        .to_string(),
            };
        }
        if [
            "econnrefused",
            "enotfound",
            "fetch failed",
            "networkerror",
            "timed out",
            "timeout",
            "socket hang up",
        ]
        .iter()
        .any(|needle| has(needle))
        {
            return failed(
                true,
                format!(
                    "Couldn't reach the configured OpenCode server at {server_url}. Check that the server is running and the URL is correct."
                ),
            );
        }
        return failed(
            true,
            detail
                .unwrap_or("Failed to connect to the configured OpenCode server.")
                .to_string(),
        );
    }

    if has("enoent") || has("notfound") {
        return failed(
            false,
            "OpenCode CLI (`opencode`) is not installed or not on PATH.".to_string(),
        );
    }
    if has("quarantine") {
        return failed(
            true,
            "macOS is blocking the OpenCode binary (quarantine). Run `xattr -d com.apple.quarantine $(which opencode)` to fix this.".to_string(),
        );
    }
    if has("invalid code signature") || has("corrupted") {
        return failed(
            true,
            "macOS killed the OpenCode process due to an invalid code signature. The binary may be corrupted. Try reinstalling OpenCode.".to_string(),
        );
    }

    let failure_label = match phase {
        ProbePhase::Inventory => "Failed to load OpenCode provider inventory",
        ProbePhase::Version => "Failed to execute OpenCode CLI health check",
    };
    failed(
        true,
        match detail {
            Some(detail) => format!("{failure_label}: {detail}"),
            None => format!("{failure_label}."),
        },
    )
}

/// `logDiscoveryFailure`: the "OpenCode discovery failed" warning, on stderr.
pub fn log_discovery_failure(
    phase: &str,
    is_external_server: bool,
    version: Option<&str>,
    cause: Option<&str>,
) {
    eprintln!(
        "{}",
        discovery_failure_warning(phase, is_external_server, version, cause)
    );
}

fn discovery_failure_warning(
    phase: &str,
    is_external_server: bool,
    version: Option<&str>,
    cause: Option<&str>,
) -> String {
    let outcome = if cause.is_some() { "failed" } else { "empty" };
    let server_mode = if is_external_server {
        "external"
    } else {
        "managed"
    };
    let mut warning = format!(
        "OpenCode discovery failed provider=opencode phase={phase} outcome={outcome} serverMode={server_mode}"
    );
    if let Some(version) = version {
        warning.push_str(&format!(" version={version}"));
    }
    if let Some(cause) = cause {
        warning.push_str(&format!(" cause={cause}"));
    }
    warning
}

pub(crate) fn title_case_slug(value: &str) -> String {
    value
        .split(['-', '_', '/'])
        .filter_map(|segment| {
            let mut chars = segment.chars();
            let first = chars.next()?;
            Some(first.to_uppercase().chain(chars).collect::<String>())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn reasoning_variant_label(value: &str) -> String {
    if value == "xhigh" {
        "Extra High".to_string()
    } else {
        title_case_slug(value)
    }
}

fn infer_default_variant<'a>(provider_id: &str, variants: &[&'a str]) -> Option<&'a str> {
    if let [only] = variants {
        return Some(only);
    }
    let find = |wanted: &str| variants.iter().copied().find(|variant| *variant == wanted);
    if provider_id == "anthropic" || provider_id.starts_with("google") {
        return find("high");
    }
    if matches!(provider_id, "openai" | "opencode" | "opencode-go") {
        return find("medium").or_else(|| find("high"));
    }
    None
}

fn choice(id: &str, label: &str, is_default: bool) -> ProviderOptionChoice {
    ProviderOptionChoice {
        id: id.to_string(),
        label: label.to_string(),
        description: None,
        is_default: is_default.then_some(true),
    }
}

fn select(
    id: &str,
    label: &str,
    options: Vec<ProviderOptionChoice>,
    current_value: Option<&str>,
) -> ProviderOptionDescriptor {
    ProviderOptionDescriptor::Select(SelectProviderOptionDescriptor {
        id: id.to_string(),
        label: label.to_string(),
        description: None,
        kind: SelectType::Select,
        options,
        current_value: current_value.map(str::to_string),
        prompt_injected_values: None,
        role: None,
    })
}

/// Without an inferable default, a Default choice lets the user go back to sending no variant.
fn open_code_variant_descriptors(
    provider_id: &str,
    variants: &[&str],
) -> Vec<ProviderOptionDescriptor> {
    if variants.is_empty() {
        return Vec::new();
    }
    let inferred = infer_default_variant(provider_id, variants);
    let mut options: Vec<_> = variants
        .iter()
        .map(|id| choice(id, &reasoning_variant_label(id), inferred == Some(*id)))
        .collect();
    if inferred.is_none() {
        options.insert(0, choice(DEFAULT_VARIANT_CHOICE_ID, "Default", false));
    }
    vec![select(
        "variant",
        "Reasoning",
        options,
        Some(inferred.unwrap_or(DEFAULT_VARIANT_CHOICE_ID)),
    )]
}

fn agent_name(agent: &Value) -> &str {
    agent["name"].as_str().unwrap_or_default()
}

fn infer_default_agent<'a>(agents: &[&'a Value]) -> Option<&'a str> {
    agents
        .iter()
        .find(|agent| agent_name(agent) == "build")
        .or_else(|| agents.first())
        .map(|agent| agent_name(agent))
}

pub fn default_open_code_model_capabilities() -> ModelCapabilities {
    ModelCapabilities {
        option_descriptors: Some(vec![
            select(
                "variant",
                "Reasoning",
                vec![
                    choice("low", "Low", false),
                    choice("medium", "Medium", true),
                    choice("high", "High", false),
                    choice("xhigh", "Extra High", false),
                ],
                Some("medium"),
            ),
            select(
                "agent",
                "Agent",
                vec![
                    choice("build", "Build", true),
                    choice("plan", "Plan", false),
                ],
                Some("build"),
            ),
        ]),
    }
}

/// `model` is a `ProviderListResponse` catalog model; `agents` are SDK `Agent`s.
pub(crate) fn open_code_capabilities_for_model(
    provider_id: &str,
    model: &Value,
    agents: &[Value],
) -> ModelCapabilities {
    let variant_values: Vec<&str> = model["variants"]
        .as_object()
        .map(|variants| variants.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let primary_agents: Vec<&Value> = agents
        .iter()
        .filter(|agent| {
            agent["hidden"] != true && (agent["mode"] == "primary" || agent["mode"] == "all")
        })
        .collect();
    let default_agent = infer_default_agent(&primary_agents);
    let agent_options: Vec<_> = primary_agents
        .iter()
        .map(|agent| {
            let name = agent_name(agent);
            choice(name, &title_case_slug(name), default_agent == Some(name))
        })
        .collect();
    let mut descriptors = open_code_variant_descriptors(provider_id, &variant_values);
    if !agent_options.is_empty() {
        descriptors.push(select(
            "agent",
            "Agent",
            agent_options,
            default_agent.filter(|name| !name.is_empty()),
        ));
    }
    ModelCapabilities {
        option_descriptors: Some(descriptors),
    }
}

pub mod check_open_code2;
pub mod open_code_release;
pub mod read_settled_open_code2_catalog;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn descriptors(provider_id: &str, model: Value, agents: &[Value]) -> Value {
        serde_json::to_value(
            open_code_capabilities_for_model(provider_id, &model, agents).option_descriptors,
        )
        .expect("serializes")
    }

    fn agents() -> Vec<Value> {
        vec![
            json!({ "name": "build", "hidden": false, "mode": "primary" }),
            json!({ "name": "plan", "hidden": false, "mode": "primary" }),
        ]
    }

    #[test]
    fn emits_variant_and_agent_defaults() {
        let model = json!({ "variants": {
            "none": {}, "low": {}, "medium": {}, "high": {}, "xhigh": {}
        } });
        let found = descriptors("openai", model, &agents());
        assert_eq!(found[0]["options"][2]["id"], "medium");
        assert_eq!(found[0]["options"][2]["isDefault"], true);
        assert_eq!(found[0]["options"][4]["label"], "Extra High");
        assert_eq!(found[1]["currentValue"], "build");
    }

    #[test]
    fn offers_a_default_choice_without_an_inferable_default() {
        let model = json!({ "variants": { "low": {}, "medium": {}, "high": {} } });
        let found = descriptors("acme", model, &[]);
        assert_eq!(
            found[0]["options"][0],
            json!({ "id": "t3:default", "label": "Default" })
        );
        assert_eq!(found[0]["currentValue"], "t3:default");
        let ids: Vec<_> = found[0]["options"]
            .as_array()
            .expect("options")
            .iter()
            .skip(1)
            .map(|option| option["id"].clone())
            .collect();
        assert_eq!(ids, ["low", "medium", "high"]);
    }

    #[test]
    fn keeps_agent_without_inventing_reasoning() {
        for model in [json!({ "variants": {} }), json!({})] {
            assert_eq!(
                descriptors("opencode", model, &agents()),
                json!([{
                    "id": "agent", "label": "Agent", "type": "select",
                    "options": [
                        { "id": "build", "label": "Build", "isDefault": true },
                        { "id": "plan", "label": "Plan" },
                    ],
                    "currentValue": "build",
                }])
            );
        }
    }

    fn external(cause: &str, url: &str) -> FormattedProbeError {
        format_open_code_probe_error(Some(cause), true, ProbePhase::Version, url)
    }

    #[test]
    fn keeps_explicit_authentication_rejection_actionable() {
        for detail in [
            "401 Unauthorized",
            "403 Forbidden",
            "status=401 body={}",
            "status=403 body={}",
            "HTTP 401",
            "HTTP/1.1 403",
            "Response status code: 401",
            "Response status code: 403",
            "Request failed with status code 401",
            "Request failed with status code 403",
        ] {
            let found = external(detail, "http://127.0.0.1:9999");
            assert!(found.unauthenticated, "{detail}");
            assert_eq!(
                found.message,
                "OpenCode server rejected authentication. Check the server URL and password."
            );
        }
    }

    #[test]
    fn keeps_connection_failures_on_auth_like_ports_retryable() {
        for port in [401, 403, 4010, 4030] {
            let url = format!("http://127.0.0.1:{port}");
            let found = external(&format!("connect ECONNREFUSED 127.0.0.1:{port}"), &url);
            assert!(!found.unauthenticated);
            assert_eq!(
                found.message,
                format!(
                    "Couldn't reach the configured OpenCode server at {url}. Check that the server is running and the URL is correct."
                )
            );
        }
    }

    #[test]
    fn keeps_other_details() {
        assert_eq!(
            external("OpenCode server refused the connection.", "u").message,
            "OpenCode server refused the connection."
        );
        assert_eq!(
            external("An error occurred in Effect.tryPromise", "u").message,
            "Failed to connect to the configured OpenCode server."
        );
        let local = |cause, phase| format_open_code_probe_error(cause, false, phase, "");
        assert_eq!(
            local(Some("opencode models failed"), ProbePhase::Inventory).message,
            "Failed to load OpenCode provider inventory: opencode models failed"
        );
        assert_eq!(
            local(None, ProbePhase::Version).message,
            "Failed to execute OpenCode CLI health check."
        );
        assert!(!local(Some("spawn ENOENT"), ProbePhase::Version).installed);
        assert!(
            local(Some("quarantine"), ProbePhase::Version)
                .message
                .starts_with("macOS is blocking")
        );
        assert!(
            local(Some("file corrupted"), ProbePhase::Version)
                .message
                .starts_with("macOS killed")
        );
    }

    #[test]
    fn annotates_discovery_failures() {
        assert_eq!(
            discovery_failure_warning("models", true, Some("2.0.18"), None),
            "OpenCode discovery failed provider=opencode phase=models outcome=empty \
             serverMode=external version=2.0.18"
        );
        for phase in ["version", "inventory", "models"] {
            assert_eq!(
                discovery_failure_warning(phase, false, None, Some("discovery connection reset")),
                format!(
                    "OpenCode discovery failed provider=opencode phase={phase} outcome=failed \
                     serverMode=managed cause=discovery connection reset"
                )
            );
        }
    }
}
