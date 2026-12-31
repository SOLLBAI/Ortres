//! What the source control page works out from the server's answers.

use serde_json::{Map, Value, json};

use super::copy;
use crate::screens::settings::connected::{flag, list, text};
use crate::screens::settings::model_choice::offered;
use crate::screens::thread::composer::model::catalog::find_model;

/// `MAX_ISSUE_TRACKER_ADDITIONAL_SCOPES`, and the first scope beside them.
const MOST_SCOPES: usize = 251;

pub struct AppSignIn {
    pub name: &'static str,
    pub host: &'static str,
    pub install_url: &'static str,
    pub revoke_url: &'static str,
}

pub struct Credentials {
    pub public_host: &'static str,
    pub cli: &'static str,
    pub cli_label: &'static str,
    pub login: &'static str,
    pub token_variable: &'static str,
    pub token_access: &'static str,
    /// Where a token is made, after `https://{host}`.
    pub token_path: &'static str,
    pub app: Option<AppSignIn>,
}

pub struct Field {
    pub key: &'static str,
    pub title: &'static str,
    pub about: &'static str,
    pub example: &'static str,
    pub is_secret: bool,
}

/// What can be set up for a host, by its `packages/source-control-*` definition.
pub enum Setup {
    Credentials(&'static Credentials),
    Fields(&'static [Field]),
}

static GITHUB: Credentials = Credentials {
    public_host: "github.com",
    cli: "gh",
    cli_label: "GitHub CLI",
    login: "gh auth login",
    token_variable: "GH_TOKEN",
    token_access: "read and write access to pull requests and contents",
    token_path: "/settings/personal-access-tokens/new",
    app: Some(AppSignIn {
        name: "Ortres for GitHub",
        host: "github.com",
        install_url: "https://github.com/apps/t3-code-for-github/installations/new",
        revoke_url: "https://github.com/settings/apps/authorizations",
    }),
};

static TANSTACK: Credentials = Credentials {
    public_host: "source.tanstack.com",
    cli: "src",
    cli_label: "TanStack Source CLI",
    login: "src auth login --web",
    token_variable: "SRC_TOKEN",
    token_access: "read and write access to repositories, issues and pull requests",
    token_path: "/settings/tokens",
    app: None,
};

static BITBUCKET: [Field; 3] = [
    Field {
        key: "accessToken",
        title: "Access token",
        about: "Scoped to one repository, project, or workspace. Create it in that item's Bitbucket settings.",
        example: "",
        is_secret: true,
    },
    Field {
        key: "email",
        title: "Atlassian account email",
        about: "With an API token instead of an access token.",
        example: "you@example.com",
        is_secret: false,
    },
    Field {
        key: "apiToken",
        title: "API token",
        about: "Reaches every repository your Atlassian account can. Give it read and write access to repositories and pull requests, plus read:user:bitbucket and read:workspace:bitbucket.",
        example: "",
        is_secret: true,
    },
];

static GITCAFE: [Field; 1] = [Field {
    key: "token",
    title: "Token",
    about: "A git.cafe token, used before CAFE_TOKEN and the cafe login, so GitCafe works without the CLI signed in.",
    example: "",
    is_secret: true,
}];

pub fn setup(kind: &str) -> Option<Setup> {
    match kind {
        "github" => Some(Setup::Credentials(&GITHUB)),
        "tanstack-source" => Some(Setup::Credentials(&TANSTACK)),
        "bitbucket" => Some(Setup::Fields(&BITBUCKET)),
        "gitcafe" => Some(Setup::Fields(&GITCAFE)),
        _ => None,
    }
}

/// A value the server wraps as an `Option`.
pub fn some<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    text(&value[key], "value")
}

/// A stored secret is a text, a reference to a secret manager, or the server's redaction mark.
pub fn is_stored(secret: &Value) -> bool {
    match secret {
        Value::Null => false,
        Value::String(secret) => !secret.is_empty(),
        _ => true,
    }
}

pub fn is_offered(settings: &Value, kind: &str) -> bool {
    settings["offeredSourceControlProviders"][kind]
        .as_bool()
        .unwrap_or(kind == "github")
}

pub fn is_not_ready(item: &Value) -> bool {
    flag(item, "implemented") == Some(false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dot {
    Good,
    Missing,
    Muted,
}

pub fn dot(item: &Value) -> Dot {
    let is_available = text(item, "status") == Some("available");
    if is_not_ready(item) {
        return Dot::Muted;
    }
    match item.get("auth") {
        Some(auth) if is_available && text(auth, "status") == Some("authenticated") => Dot::Good,
        Some(_) => Dot::Muted,
        None if is_available => Dot::Good,
        None => Dot::Missing,
    }
}

/// The line under a tool or a host. The account stands apart, so that it can be hidden.
#[derive(Debug, PartialEq, Eq)]
pub enum Summary {
    Text(String),
    SignedIn {
        account: Option<String>,
        detail: Option<String>,
    },
}

pub fn summary(item: &Value) -> Summary {
    let label = text(item, "label").unwrap_or_default();
    let hint = text(item, "installHint").unwrap_or_default();
    if is_not_ready(item) {
        return Summary::Text(format!("Support for {label} is coming soon."));
    }
    if text(item, "status") != Some("available") {
        return Summary::Text(format!("Not available on this server: {hint}"));
    }
    let Some(auth) = item.get("auth") else {
        return Summary::Text("Available".to_owned());
    };
    let detail = some(auth, "detail");
    let signed_out = || {
        let Some(tool) = text(item, "executable") else {
            return format!("Available. {hint}");
        };
        let is_any_login_good = list(auth, "accounts")
            .iter()
            .any(|login| flag(login, "authenticated") == Some(true));
        if is_any_login_good {
            return detail.map_or_else(
                || format!("Every {label} host is turned off."),
                str::to_owned,
            );
        }
        format!(
            "{label} is not authenticated on this server. Sign in or configure credentials using the {tool} tool on the server host to enable change request features."
        )
    };
    Summary::Text(match text(auth, "status") {
        Some("authenticated") => {
            return Summary::SignedIn {
                account: some(auth, "account").map(str::to_owned),
                detail: detail.map(str::to_owned),
            };
        }
        Some("unauthenticated") => signed_out(),
        _ => format!("Could not verify {label}. {}", detail.unwrap_or(hint)),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub struct HostLogins {
    pub host: String,
    pub active: Option<String>,
    pub usable: Vec<String>,
    /// Logins that cannot be used, with what the tool said about them.
    pub broken: Vec<(String, Option<String>)>,
    pub variable: Option<String>,
}

/// `groupHostAccounts`
pub fn host_logins(auth: &Value) -> Vec<HostLogins> {
    let mut groups: Vec<HostLogins> = Vec::new();
    for login in list(auth, "accounts") {
        let host = text(login, "host").unwrap_or_default();
        let at = groups
            .iter()
            .position(|group| group.host == host)
            .unwrap_or_else(|| {
                groups.push(HostLogins {
                    host: host.to_owned(),
                    active: None,
                    usable: Vec::new(),
                    broken: Vec::new(),
                    variable: None,
                });
                groups.len() - 1
            });
        let group = &mut groups[at];
        let account = text(login, "account").unwrap_or_default().to_owned();
        if let Some(variable) = text(login, "environmentVariable") {
            group.variable.get_or_insert(variable.to_owned());
        } else if flag(login, "authenticated") == Some(true) {
            if flag(login, "active") == Some(true) {
                group.active.get_or_insert(account.clone());
            }
            group.usable.push(account);
        } else {
            let error = text(login, "error").map(str::to_owned);
            group.broken.push((account, error));
        }
    }
    for group in &mut groups {
        if group.active.is_none() {
            group.active = group.usable.first().cloned();
        }
    }
    groups
}

/// `nextHostAccountChoices`: a host that is on and follows the active login needs no entry.
pub fn next_hosts(
    hosts: &Value,
    host: &str,
    enabled: Option<bool>,
    account: Option<Option<&str>>,
) -> Value {
    let previous = &hosts[host];
    let enabled = enabled.unwrap_or(flag(previous, "enabled") != Some(false));
    let account = account.unwrap_or_else(|| text(previous, "account"));
    let mut next = hosts.as_object().cloned().unwrap_or_default();
    next.remove(host);
    if !enabled || account.is_some() {
        let mut choice = json!({ "enabled": enabled });
        if let Some(account) = account {
            choice["account"] = json!(account);
        }
        next.insert(host.to_owned(), choice);
    }
    Value::Object(next)
}

/// A map with one entry changed. The rest goes back as it came: the server knows its own
/// redaction marks and keeps those secrets.
pub fn with_entry(map: &Value, key: &str, value: Value) -> Value {
    let mut next = map.as_object().cloned().unwrap_or_default();
    next.insert(key.to_owned(), value);
    Value::Object(next)
}

/// The model a switch for a separate model starts with: the first of the models in use that can
/// be chosen, else the first one on offer.
pub fn seed(config: &Value, in_use: &[&Value], writes_text: bool) -> Option<Value> {
    let usable = |selection: &&&Value| {
        let instance = text(selection, "instanceId").unwrap_or_default();
        let model = text(selection, "model").unwrap_or_default();
        find_model(config, instance, model).is_some()
    };
    if let Some(selection) = in_use.iter().find(usable) {
        return Some((*selection).clone());
    }
    let (value, _) = offered(config, None, writes_text).into_iter().next()?;
    let (instance, model) = value.split_once('\n')?;
    Some(json!({ "instanceId": instance, "model": model }))
}

/// Trackers in the order of the page: each one, then the accounts added to it.
pub fn trackers(answer: &Value) -> Vec<&Value> {
    let accounts = list(answer, "accounts");
    list(answer, "trackers")
        .iter()
        .flat_map(|tracker| {
            let kind = text(tracker, "tracker");
            let added = accounts
                .iter()
                .filter(move |account| text(account, "tracker") == kind);
            std::iter::once(tracker).chain(added)
        })
        .collect()
}

pub fn tracker_id(tracker: &Value) -> String {
    let word = |key| text(tracker, key).unwrap_or_default();
    format!("{}/{}", word("tracker"), word("accountId"))
}

pub fn is_connected(tracker: &Value) -> bool {
    flag(tracker, "connected") == Some(true)
}

/// Every project's binding, whichever account it was made with.
pub fn bindings(answer: &Value) -> Map<String, Value> {
    let mut all = answer["bindings"].as_object().cloned().unwrap_or_default();
    if let Some(added) = answer["accountBindings"].as_object() {
        all.extend(added.clone());
    }
    all
}

fn is_for(binding: &Value, tracker: &Value) -> bool {
    ["tracker", "accountId"]
        .iter()
        .all(|key| text(binding, key) == text(tracker, key))
}

/// The scopes a project reads through this account of the tracker.
pub fn bound(tracker: &Value, binding: Option<&Value>) -> Vec<String> {
    let Some(binding) = binding.filter(|binding| is_for(binding, tracker)) else {
        return Vec::new();
    };
    text(binding, "scope")
        .into_iter()
        .chain(
            list(binding, "additionalScopes")
                .iter()
                .filter_map(Value::as_str),
        )
        .map(str::to_owned)
        .collect()
}

pub fn tracker_summary(tracker: &Value, bindings: &Map<String, Value>) -> String {
    if !is_connected(tracker) {
        let credential = text(&tracker["credential"], "label").unwrap_or_default();
        return format!(
            "Not connected. Add a {} to list its issues.",
            credential.to_lowercase()
        );
    }
    let Some(account) = text(tracker, "account") else {
        return text(tracker, "detail").unwrap_or(copy::REJECTED).to_owned();
    };
    let linked = bindings
        .values()
        .filter(|binding| is_for(binding, tracker))
        .count();
    match linked {
        0 => format!(
            "Connected as {account} · no projects linked yet. Pick a {} for a project to list its issues.",
            text(tracker, "scopeNoun").unwrap_or_default()
        ),
        1 => format!("Connected as {account} · 1 project linked"),
        linked => format!("Connected as {account} · {linked} projects linked"),
    }
}

/// What a project can be bound to: the tracker's scopes and those it is bound to already.
pub fn scope_options(tracker: &Value, bound: &[String]) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = list(tracker, "scopes")
        .iter()
        .filter_map(|scope| Some((text(scope, "key")?, text(scope, "name")?)))
        .map(|(key, name)| (key.to_owned(), format!("{name} ({key})")))
        .collect();
    for key in bound {
        if !options.iter().any(|(offered, _)| offered == key) {
            options.push((key.clone(), format!("{key} ({key})")));
        }
    }
    if bound.len() >= MOST_SCOPES {
        options.retain(|(key, _)| bound.contains(key));
    }
    options
}

pub fn scope_names(tracker: &Value, bound: &[String]) -> String {
    let name = |key: &String| {
        list(tracker, "scopes")
            .iter()
            .find(|scope| text(scope, "key") == Some(key))
            .and_then(|scope| text(scope, "name"))
            .unwrap_or(key)
            .to_owned()
    };
    bound.iter().map(name).collect::<Vec<_>>().join(", ")
}

/// The request that adds or takes away one scope. The first scope stays first, because agents
/// file new issues there.
pub fn bind_input(project: &str, tracker: &Value, bound: &[String], toggled: &str) -> Value {
    let mut scopes = bound.to_vec();
    match scopes.iter().position(|scope| scope == toggled) {
        Some(at) => {
            scopes.remove(at);
        }
        None => scopes.push(toggled.to_owned()),
    }
    let account = text(tracker, "accountId");
    let mut input = json!({ "projectId": project, "binding": null });
    let Some((first, rest)) = scopes.split_first() else {
        if let Some(account) = account {
            input["accountId"] = json!(account);
        }
        return input;
    };
    let mut binding = json!({ "tracker": tracker["tracker"], "scope": first });
    if let Some(account) = account {
        binding["accountId"] = json!(account);
    }
    if !rest.is_empty() {
        binding["additionalScopes"] = json!(rest);
    }
    input["binding"] = binding;
    input
}
