//! What the app library holds and which of it can change.

use serde_json::{Value, json};

use super::super::connected::{flag, list, text};
use super::strings as copy;

/// `project` and `harness` assets belong to that folder or harness, everything else to the app.
pub fn is_shared_skill(skill: &Value) -> bool {
    !matches!(text(skill, "origin"), Some("project" | "harness"))
}

pub fn is_shared_server(server: &Value) -> bool {
    !matches!(text(server, "origin"), Some("project" | "harness"))
}

/// Server rows the user can edit: all of the library and project folders, not harness files.
pub fn can_edit(server: &Value) -> bool {
    is_shared_server(server) || is_of_project(server)
}

/// What lies in a project's folder, and is not installed.
pub fn is_of_project(asset: &Value) -> bool {
    text(asset, "origin") == Some("project")
}

fn is_of_harness(server: &Value) -> bool {
    text(server, "origin") == Some("harness")
}

/// Codex keeps its servers in a TOML file, which is only read.
pub fn can_remove(server: &Value) -> bool {
    is_shared_server(server)
        || is_of_project(server)
        || is_of_harness(server) && text(server, "source") != Some("Codex")
}

/// Only these harnesses have a setting that turns a server off.
pub fn can_switch(server: &Value) -> bool {
    is_shared_server(server)
        || is_of_harness(server) && matches!(text(server, "source"), Some("Kilo Code" | "OpenCode"))
}

/// The request about a server; one of a harness is named with its file, a project's with
/// its folder.
pub fn server_input(server: &Value, roots: &Value) -> Value {
    let mut input = json!({ "name": server["name"], "projectRoots": roots });
    if is_of_project(server) {
        input["scope"] = json!("project");
        input["projectPath"] = json!(project_root(server));
    } else if !is_shared_server(server) {
        input["path"] = server["path"].clone();
    }
    input
}

/// The project folder of a `.mcp.json` server path.
fn project_root(server: &Value) -> String {
    let path = text(server, "path").unwrap_or_default();
    path.strip_suffix("/.mcp.json")
        .or_else(|| path.strip_suffix("\\.mcp.json"))
        .unwrap_or(path)
        .to_owned()
}

/// `KEY=VALUE` rows, one per line, as the form takes them.
pub fn rows(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let (name, value) = line.split_once('=').unwrap_or((line, ""));
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some(json!({ "name": name, "value": value.trim() }))
        })
        .collect()
}

/// The transport form fields as the server's `mcpServers` entry, or none without a command/URL.
pub fn transport_input(
    transport: &str,
    command: &str,
    url: &str,
    args: &str,
    env: &str,
    headers: &str,
) -> Option<Value> {
    if transport == "http" {
        let url = url.trim();
        if url.is_empty() {
            return None;
        }
        let mut input = json!({ "type": "http", "url": url });
        let headers = rows(headers);
        if !headers.is_empty() {
            input["headers"] = json!(headers);
        }
        Some(input)
    } else {
        let command = command.trim();
        if command.is_empty() {
            return None;
        }
        let args: Vec<&str> = args
            .lines()
            .map(str::trim)
            .filter(|arg| !arg.is_empty())
            .collect();
        let mut input = json!({
            "type": "stdio",
            "command": command,
            "args": args,
        });
        let env = rows(env);
        if !env.is_empty() {
            input["env"] = json!(env);
        }
        Some(input)
    }
}

fn is_named(skill: &Value, other: &Value) -> bool {
    let names = |it| {
        [text(it, "slug"), text(it, "name")]
            .into_iter()
            .flatten()
            .map(str::to_lowercase)
    };
    names(skill).any(|name| names(other).any(|other| other == name))
}

/// A skill of a project or harness that the library does not have yet; adding one it has would
/// replace that one.
pub fn can_add(result: &Value, skill: &Value) -> bool {
    !is_shared_skill(skill)
        && !list(result, "skills")
            .iter()
            .any(|it| is_shared_skill(it) && is_named(it, skill))
}

/// `marketplaceItemSlug`
fn item_slug(id: &str) -> String {
    let name = id.split_once(':').map_or(id, |(_, name)| name);
    let is_kept = |it: char| it.is_ascii_alphanumeric() || matches!(it, '.' | '_' | '-');
    let mut slug = String::new();
    let mut was_kept = true;
    for it in name.chars() {
        if is_kept(it) {
            slug.push(it);
        } else if was_kept {
            slug.push('-');
        }
        was_kept = is_kept(it);
    }
    slug.to_lowercase()
}

/// `skillUpdateItem`: the marketplace item that has a newer version of a skill.
pub fn update_item<'a>(marketplace: &'a Value, skill: &Value) -> Option<&'a str> {
    let slug = text(skill, "slug")?.to_lowercase();
    list(marketplace, "items")
        .iter()
        .filter(|item| {
            text(item, "category") == Some("skill")
                && flag(&item["installation"], "updateAvailable") == Some(true)
        })
        .filter_map(|item| text(item, "id"))
        .find(|id| item_slug(id) == slug)
}

/// What a failed call says. A server from before the app library does not know the request.
pub fn failure(error: &str, otherwise: &'static str) -> String {
    if error.contains("Unknown request tag") {
        copy::RESTART_REQUIRED_MESSAGE.to_owned()
    } else if error.is_empty() {
        otherwise.to_owned()
    } else {
        error.to_owned()
    }
}
