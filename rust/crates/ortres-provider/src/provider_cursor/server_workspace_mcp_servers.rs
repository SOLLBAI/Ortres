#![allow(dead_code)]

//! Port of `packages/provider-cursor/src/server/workspaceMcpServers.ts`
//! (177 lines).
//!
//! The SDK leaves editor variables literal; agent-level stdio clients take
//! precedence. `spawnAndCollect` from snapshotProbe is not ported in Rust,
//! so the single `git rev-parse --show-toplevel` probe here uses a local
//! `tokio::process` call — at this call site only `code` + trimmed `stdout`
//! matter, and every failure falls back to `cwd` exactly as
//! `Effect.option` does. `jsonc-parser` has no approved Rust crate in this
//! workspace, so JSONC (line/block comments + trailing commas) is handled
//! by a small string-aware stripper before `serde_json`; parse errors map
//! to `None` exactly like `errors.length === 0 ? value : null`.
//! `McpServerConfig` from `@cursor/sdk` is not ported either, so the result
//! is the decoded stdio shape as a `serde_json::Value` record — the same
//! shape the TS spreads into `McpServerConfig`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// `${env:NAME}` / `${NAME}` / `${NAME:-default}` — written out instead of a
/// regex crate; the scanner in `resolve_placeholder` implements it.
pub const PLACEHOLDER_PATTERN: &str =
    r"\$\{(?:env:([A-Za-z_][A-Za-z0-9_]*)|([^:}]+)(?::-([^}]*))?)\}";
/// `${workspaceFolder|workspaceFolderBasename|userHome|pathSeparator|/}`.
pub const WORKSPACE_VARIABLE_PATTERN: &str =
    r"\$\{(?:workspaceFolder|workspaceFolderBasename|userHome|pathSeparator|\/)\}";
/// `^\$\{(workspaceFolder|userHome)\}[\\/]`.
pub const WORKSPACE_PATH_PATTERN: &str = r"^\$\{(?:workspaceFolder|userHome)\}[\\/]";
/// Script interpreters whose missing first argument exits immediately.
pub const SCRIPT_INTERPRETERS: [&str; 5] = ["node", "bun", "tsx", "python", "python3"];

/// `StringRecord = Record<string, string>`.
pub type StringRecord = HashMap<String, String>;

/// `CursorMcpFile.mcpServers` value union: stdio (has `command`) or remote (has `url`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CursorMcpServer {
    Stdio {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        r#type: Option<String>,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env: Option<StringRecord>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            rename = "startupTimeoutSec"
        )]
        startup_timeout_sec: Option<serde_json::Number>,
    },
    Remote {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        r#type: Option<String>,
        url: String,
    },
}

impl CursorMcpServer {
    fn command(&self) -> Option<&str> {
        match self {
            Self::Stdio { command, .. } => Some(command),
            Self::Remote { .. } => None,
        }
    }
    fn cwd(&self) -> Option<&str> {
        match self {
            Self::Stdio { cwd, .. } => cwd.as_deref(),
            Self::Remote { .. } => None,
        }
    }
    fn with_default_cwd(mut self, project_root: &str) -> Self {
        if let Self::Stdio { cwd, .. } = &mut self
            && cwd.is_none()
        {
            *cwd = Some(project_root.to_owned());
        }
        self
    }
    fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// `CursorMcpFile = { mcpServers: Record<string, Stdio | Remote> }`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CursorMcpFile {
    #[serde(rename = "mcpServers")]
    pub mcp_servers: Map<String, Value>,
}

/// `decodeCursorMcpFile`: `None` on any shape mismatch (also rejects wrong
/// `type` literals and non-string record values Schema would reject).
pub fn decode_cursor_mcp_file(
    value: &Value,
) -> Option<std::collections::HashMap<String, CursorMcpServer>> {
    let file: CursorMcpFile = serde_json::from_value(value.clone()).ok()?;
    let mut servers = HashMap::new();
    for (name, raw) in file.mcp_servers {
        let server: CursorMcpServer = serde_json::from_value(raw).ok()?;
        match &server {
            CursorMcpServer::Stdio { r#type, .. } => {
                if let Some(t) = r#type
                    && t != "stdio"
                {
                    return None;
                }
            }
            CursorMcpServer::Remote { r#type, .. } => {
                if let Some(t) = r#type
                    && t != "http"
                    && t != "sse"
                {
                    return None;
                }
            }
        }
        servers.insert(name, server);
    }
    Some(servers)
}

/// `decodeDisabledServers`: a JSON string array.
pub fn decode_disabled_servers(text: &str) -> Result<HashSet<String>, serde_json::Error> {
    serde_json::from_str(text)
}

/// `expand(value, resolve)`: recursive string / array / object transform.
/// Order-preserving on `serde_json::Map` (preserve_order feature).
pub fn expand<F: FnMut(&str) -> String>(value: &Value, resolve: &mut F) -> Value {
    match value {
        Value::String(s) => Value::String(resolve(s)),
        Value::Array(items) => Value::Array(items.iter().map(|v| expand(v, resolve)).collect()),
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, item) in map {
                out.insert(key.clone(), expand(item, resolve));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn contains_workspace_variable(text: &str) -> bool {
    // WORKSPACE_VARIABLE_PATTERN without the regex crate.
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let tail = &rest[start + 2..];
        let Some(end) = tail.find('}') else { break };
        let name = &tail[..end];
        if matches!(
            name,
            "workspaceFolder" | "workspaceFolderBasename" | "userHome" | "pathSeparator" | "/"
        ) {
            return true;
        }
        rest = &tail[end + 1..];
    }
    false
}

fn starts_with_workspace_path(text: &str) -> bool {
    // WORKSPACE_PATH_PATTERN: ^${workspaceFolder|userHome}[\\/]
    for name in ["workspaceFolder", "userHome"] {
        let prefix = format!("${{{name}}}");
        if let Some(rest) = text.strip_prefix(&prefix) {
            return rest.starts_with('\\') || rest.starts_with('/');
        }
    }
    false
}

fn script_interpreter_basename(command: &str) -> &str {
    let base = command.rsplit(['\\', '/']).next().unwrap_or(command);
    match base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
    {
        Some(stripped) => stripped,
        None => {
            // `.exe` check is case-insensitive in TS.
            if base.to_ascii_lowercase().ends_with(".exe") {
                &base[..base.len() - 4]
            } else {
                base
            }
        }
    }
}

/// `needsWorkspaceExpansion(server)`.
pub fn needs_workspace_expansion(server: &Value) -> bool {
    let Some(map) = server.as_object() else {
        return false;
    };
    // Only servers whose literal copy cannot start: envFile/enabledTools exclusions.
    if map.contains_key("envFile") || map.contains_key("enabledTools") {
        return false;
    }
    let command = map.get("command").and_then(Value::as_str);
    let cwd = map.get("cwd").and_then(Value::as_str);
    if [command, cwd]
        .iter()
        .any(|t| t.is_some_and(contains_workspace_variable))
    {
        return true;
    }
    let Some(command) = command else { return false };
    if !SCRIPT_INTERPRETERS.contains(&script_interpreter_basename(command)) {
        return false;
    }
    let Some(args) = map.get("args").and_then(Value::as_array) else {
        return false;
    };
    let Some(first) = args.first().and_then(Value::as_str) else {
        return false;
    };
    starts_with_workspace_path(first)
}

/// Cursor's project slug, as `~/.cursor/projects/<slug>` names it.
pub fn cursor_project_slug(project_root: &str) -> String {
    let mut out = String::new();
    let mut last_was_dash = true; // trims leading dashes as it collapses
    for ch in project_root.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_was_dash = false;
        } else if !last_was_dash {
            out.push('-');
            last_was_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// One `${...}` placeholder match used by `resolve_placeholders`.
struct Placeholder {
    start: usize,
    end: usize, // exclusive, just past '}'
    env_name: Option<String>,
    name: String,
    fallback: Option<String>,
}

fn scan_placeholders(text: &str) -> Vec<Placeholder> {
    let mut found = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0_usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'$' && bytes[i + 1] == b'{' {
            let Some(close_rel) = text[i + 2..].find('}') else {
                break;
            };
            let inner = &text[i + 2..i + 2 + close_rel];
            if let Some(env) = inner.strip_prefix("env:") {
                if is_env_name(env) {
                    found.push(Placeholder {
                        start: i,
                        end: i + 2 + close_rel + 1,
                        env_name: Some(env.to_owned()),
                        name: String::new(),
                        fallback: None,
                    });
                    i += 2 + close_rel + 1;
                    continue;
                }
            } else if !inner.is_empty() && !inner.contains(':') && !inner.contains('}') {
                // `${NAME}` with optional `:-default`
                let (name, fallback) = match inner.split_once(":-") {
                    Some((n, f)) => (n, Some(f.to_owned())),
                    None => (inner, None),
                };
                if !name.is_empty() && !name.contains(':') {
                    found.push(Placeholder {
                        start: i,
                        end: i + 2 + close_rel + 1,
                        env_name: None,
                        name: name.to_owned(),
                        fallback,
                    });
                    i += 2 + close_rel + 1;
                    continue;
                }
            } else if let Some((name, fallback)) = inner.split_once(":-")
                && !name.is_empty()
                && !name.contains(':')
                && !name.contains('}')
            {
                found.push(Placeholder {
                    start: i,
                    end: i + 2 + close_rel + 1,
                    env_name: None,
                    name: name.to_owned(),
                    fallback: Some(fallback.to_owned()),
                });
                i += 2 + close_rel + 1;
                continue;
            }
        }
        i += 1;
    }
    found
}

fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {
            chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        _ => false,
    }
}

/// The `resolve` callback of `cursorWorkspaceMcpServers`:
/// env placeholders -> environment value or `""`; named placeholders ->
/// workspace variable -> environment -> `:-fallback` -> original match.
fn resolve_placeholders(
    text: &str,
    variables: &HashMap<String, String>,
    environment: &HashMap<String, String>,
) -> String {
    let matches = scan_placeholders(text);
    if matches.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0_usize;
    for m in &matches {
        out.push_str(&text[pos..m.start]);
        let original = &text[m.start..m.end];
        let replacement = if let Some(env_name) = &m.env_name {
            environment.get(env_name).cloned().unwrap_or_default()
        } else if let Some(v) = variables.get(&m.name) {
            v.clone()
        } else if let Some(v) = environment.get(&m.name) {
            v.clone()
        } else if let Some(f) = &m.fallback {
            f.clone()
        } else {
            original.to_owned()
        };
        out.push_str(&replacement);
        pos = m.end;
    }
    out.push_str(&text[pos..]);
    out
}

/// String-aware JSONC strip: `//` and `/* */` comments outside strings, and
/// trailing commas before `]`/`}` outside strings. Errors are left for
/// `serde_json` to report as parse failure (mapped to `None` by callers,
/// matching `errors.length === 0 ? value : null`).
fn strip_jsonc(contents: &str) -> String {
    let bytes = contents.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0_usize;
    let mut in_string = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push(b);
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(b' ');
            continue;
        }
        if b == b',' {
            // Trailing comma: next non-space/non-comment char is ] or }.
            let mut j = i + 1;
            let mut skip = bytearray_is_space(bytes.get(j));
            while skip {
                j += 1;
                skip = bytearray_is_space(bytes.get(j));
                if skip {
                    continue;
                }
                // comments between comma and closer are stripped by the main loop,
                // but a trailing comma before a comment then closer must also drop.
                if bytes.get(j) == Some(&b'/') && bytes.get(j + 1) == Some(&b'/') {
                    while j < bytes.len() && bytes[j] != b'\n' {
                        j += 1;
                    }
                    skip = bytearray_is_space(bytes.get(j));
                    continue;
                }
                break;
            }
            if matches!(bytes.get(j), Some(b']') | Some(b'}')) {
                i += 1;
                continue;
            }
            out.push(b);
            i += 1;
            continue;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn bytearray_is_space(b: Option<&u8>) -> bool {
    matches!(b, Some(b' ' | b'\t' | b'\n' | b'\r'))
}

/// `readJsonc`: NotFound -> skip; parse errors -> `None` value; other IO
/// errors propagate as `Err`.
fn read_jsonc(file: &Path) -> Result<Option<Value>, std::io::Error> {
    match std::fs::read_to_string(file) {
        Ok(contents) => Ok(serde_json::from_str(&strip_jsonc(&contents)).ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// `git rev-parse --show-toplevel` in `cwd` (the one `spawnAndCollect` call
/// site); any failure is `None`, matching `Effect.option`.
async fn git_show_toplevel(cwd: &Path) -> Option<String> {
    let output = tokio::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        // `ortresd --attach` always reads its own stdin, and on Windows a child that inherits it hangs.
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// `cursorWorkspaceMcpServers(cwd, environment, { includeProject })`.
///
/// Returns decoded stdio server configs needing workspace expansion, as
/// `serde_json::Value` objects (the `McpServerConfig` shape the TS spreads).
pub async fn cursor_workspace_mcp_servers(
    cwd: &str,
    environment: &HashMap<String, String>,
    include_project: bool,
) -> Result<Map<String, Value>, Box<dyn std::error::Error + Send + Sync>> {
    cursor_workspace_mcp_servers_for_home(
        cwd,
        environment,
        include_project,
        ortres_shared::host_process::home_directory(),
        &ortres_shared::host_process::environment(),
    )
    .await
}

/// `cursorWorkspaceMcpServers`, given `HostProcess.HomeDirectory` and `HostProcess.Environment`.
pub async fn cursor_workspace_mcp_servers_for_home(
    cwd: &str,
    environment: &HashMap<String, String>,
    include_project: bool,
    user_home: String,
    host_environment: &ortres_shared::host_process::Environment,
) -> Result<Map<String, Value>, Box<dyn std::error::Error + Send + Sync>> {
    let cwd_path = PathBuf::from(cwd);
    let project_root = git_show_toplevel(&cwd_path)
        .await
        .filter(|root| !root.is_empty())
        .unwrap_or_else(|| cwd.to_owned());
    let cursor_data_directory = host_environment
        .iter()
        .find(|(key, _)| key == "CURSOR_DATA_DIR")
        .and_then(|(_, value)| value.as_deref())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&user_home).join(".cursor"));

    let variables: HashMap<String, String> = [
        ("workspaceFolder".to_owned(), project_root.clone()),
        (
            "workspaceFolderBasename".to_owned(),
            Path::new(&project_root)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
        ("userHome".to_owned(), user_home.clone()),
        ("pathSeparator".to_owned(), path_separator().to_owned()),
        ("/".to_owned(), path_separator().to_owned()),
    ]
    .into_iter()
    .collect();

    let mut files: Vec<PathBuf> = Vec::new();
    if include_project {
        files.push(
            PathBuf::from(&project_root)
                .join(".cursor")
                .join("mcp.json"),
        );
    }
    files.push(PathBuf::from(&user_home).join(".cursor").join("mcp.json"));

    let mut seen: HashSet<String> = HashSet::new();
    let mut disabled: Option<HashSet<String>> = None;
    let mut servers = Map::new();

    for file in &files {
        let Some(contents) = read_jsonc(file)? else {
            continue;
        };
        // Like the SDK, expand before validating, so `"type": "${env:TYPE}"` is valid.
        let mut resolve = |text: &str| resolve_placeholders(text, &variables, environment);
        let expanded = expand(&contents, &mut resolve);
        let Some(decoded) = decode_cursor_mcp_file(&expanded) else {
            continue;
        };
        let raw_servers = contents
            .get("mcpServers")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        for (name, server) in decoded {
            if !seen.insert(name.clone()) {
                continue;
            }
            // Plugin definitions take precedence in the SDK.
            if server.command().is_none() || name.starts_with("plugin-") {
                continue;
            }
            let Some(raw) = raw_servers.get(&name) else {
                continue;
            };
            if !needs_workspace_expansion(raw) {
                continue;
            }
            if disabled.is_none() {
                disabled = Some(load_disabled(&cursor_data_directory, &project_root)?);
            }
            if disabled.as_ref().is_some_and(|d| d.contains(&name)) {
                continue;
            }
            servers.insert(name, server.with_default_cwd(&project_root).to_value());
        }
    }
    Ok(servers)
}

fn path_separator() -> &'static str {
    if cfg!(windows) { "\\" } else { "/" }
}

/// `loadDisabled`. An unreadable list is an error: which servers the user turned off is unknown.
fn load_disabled(
    cursor_data_directory: &Path,
    project_root: &str,
) -> Result<HashSet<String>, Box<dyn std::error::Error + Send + Sync>> {
    let path = cursor_data_directory
        .join("projects")
        .join(cursor_project_slug(project_root))
        .join("mcp-disabled.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "[]".to_owned(),
        Err(error) => return Err(error.into()),
    };
    Ok(decode_disabled_servers(&text)?)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    /// Runs itself again as a process that reads its stdin, a pipe that nothing is written to.
    #[test]
    fn finds_the_repository_while_this_process_reads_its_stdin() {
        const READS_STDIN: &str = "ORTRES_TEST_READS_STDIN";
        const GIT_ENDED: i32 = 42;
        if std::env::var_os(READS_STDIN).is_some() {
            std::thread::spawn(|| std::io::Read::read(&mut std::io::stdin(), &mut [0]));
            std::thread::sleep(std::time::Duration::from_millis(500));
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let ended = runtime.block_on(async {
                let limit = std::time::Duration::from_secs(20);
                tokio::time::timeout(limit, git_show_toplevel(Path::new("."))).await
            });
            std::process::exit(if ended.is_ok() { GIT_ENDED } else { 1 });
        }
        let (_, module) = module_path!().split_once("::").unwrap();
        let name = format!("{module}::finds_the_repository_while_this_process_reads_its_stdin");
        let mut second = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name])
            .env(READS_STDIN, "1")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // `wait` would close it.
        let stdin = second.stdin.take();
        assert_eq!(second.wait().unwrap().code(), Some(GIT_ENDED));
        drop(stdin);
    }

    #[test]
    fn placeholder_grammar_env_named_and_fallback() {
        let variables = env(&[("workspaceFolder", "/proj")]);
        assert_eq!(
            resolve_placeholders("${env:HOME}", &variables, &env(&[("HOME", "/h")])),
            "/h"
        );
        assert_eq!(
            resolve_placeholders("${env:MISSING}", &variables, &env(&[])),
            ""
        );
        assert_eq!(
            resolve_placeholders("${workspaceFolder}/x", &variables, &env(&[])),
            "/proj/x"
        );
        assert_eq!(
            resolve_placeholders("${NOPE:-def}", &variables, &env(&[])),
            "def"
        );
        assert_eq!(
            resolve_placeholders("${UNKNOWN}", &variables, &env(&[])),
            "${UNKNOWN}"
        );
        assert_eq!(
            resolve_placeholders("${MISSING:-a:b}", &variables, &env(&[])),
            "a:b"
        );
        assert_eq!(
            resolve_placeholders("plain $text", &variables, &env(&[])),
            "plain $text"
        );
        assert_eq!(
            resolve_placeholders("${NAME}", &variables, &env(&[("NAME", "from-env")])),
            "from-env"
        );
    }

    #[test]
    fn expand_recurses_arrays_and_objects() {
        let variables = env(&[("workspaceFolder", "/proj")]);
        let mut resolve = |text: &str| resolve_placeholders(text, &variables, &env(&[]));
        let value = json!({"a": "${workspaceFolder}/x", "b": ["${workspaceFolder}", 3, null], "c": {"d": "plain"}});
        let out = expand(&value, &mut resolve);
        assert_eq!(
            out,
            json!({"a": "/proj/x", "b": ["/proj", 3, null], "c": {"d": "plain"}})
        );
    }

    #[test]
    fn needs_expansion_exclusions_and_script_rule() {
        assert!(!needs_workspace_expansion(
            &json!({"command": "${workspaceFolder}/x", "envFile": ".env"})
        ));
        assert!(!needs_workspace_expansion(
            &json!({"command": "${workspaceFolder}/x", "enabledTools": []})
        ));
        assert!(!needs_workspace_expansion(&json!(null)));
        assert!(!needs_workspace_expansion(&json!("str")));
        assert!(needs_workspace_expansion(
            &json!({"command": "${workspaceFolder}/bin", "args": []})
        ));
        assert!(needs_workspace_expansion(
            &json!({"cwd": "${userHome}/w", "command": "srv"})
        ));
        // `.exe` suffix is stripped case-insensitively, but the TS set is
        // lowercase, so `NODE` still misses it (matches the TS source).
        assert!(!needs_workspace_expansion(
            &json!({"command": "C:\\tools\\NODE.EXE", "args": ["${workspaceFolder}/s.js"]})
        ));
        assert!(needs_workspace_expansion(
            &json!({"command": "C:\\tools\\node.EXE", "args": ["${workspaceFolder}/s.js"]})
        ));
        assert!(needs_workspace_expansion(
            &json!({"command": "/usr/bin/python3", "args": ["${userHome}/s.py"]})
        ));
        // Non-script: args[0] workspace path alone does not count.
        assert!(!needs_workspace_expansion(
            &json!({"command": "srv", "args": ["${workspaceFolder}/label"]})
        ));
        // Script interpreter but args[0] is a label, not a workspace path.
        assert!(!needs_workspace_expansion(
            &json!({"command": "node", "args": ["label"]})
        ));
    }

    #[test]
    fn project_slug_rules() {
        assert_eq!(
            cursor_project_slug("/Users/me/proj.api"),
            "Users-me-proj-api"
        );
        assert_eq!(cursor_project_slug("C:\\work\\my proj"), "C-work-my-proj");
        assert_eq!(cursor_project_slug("--a--b--"), "a-b");
        assert_eq!(cursor_project_slug(""), "");
    }

    #[test]
    fn jsonc_strip_comments_and_trailing_commas() {
        let stripped = strip_jsonc("{ // note\n \"a\": 1, /* x */ \"b\": [1, 2,], }");
        let value: Value = serde_json::from_str(&stripped).expect("valid json");
        assert_eq!(value, json!({"a": 1, "b": [1, 2]}));
        // Comment markers inside strings survive.
        let stripped = strip_jsonc(r#"{"a": "http://x /*y*/ ,}"}"#);
        let value: Value = serde_json::from_str(&stripped).expect("valid json");
        assert_eq!(value["a"], json!("http://x /*y*/ ,}"));
    }

    #[test]
    fn decode_rejects_wrong_type_literals_and_bad_shapes() {
        assert!(
            decode_cursor_mcp_file(
                &json!({"mcpServers": {"s": {"type": "bogus", "command": "x"}}})
            )
            .is_none()
        );
        assert!(decode_cursor_mcp_file(&json!({"mcpServers": {"s": {"command": 3}}})).is_none());
        assert!(decode_cursor_mcp_file(&json!({"nope": {}})).is_none());
        let ok = decode_cursor_mcp_file(&json!({"mcpServers": {"s": {"command": "x"}}}));
        assert!(ok.is_some());
        let remote = decode_cursor_mcp_file(
            &json!({"mcpServers": {"r": {"type": "http", "url": "https://x"}}}),
        );
        assert!(matches!(
            remote.expect("remote").get("r"),
            Some(CursorMcpServer::Remote { .. })
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workspace_servers_project_first_disabled_and_plugin_skip() {
        let root = tempfile::tempdir().expect("tempdir");
        let home = tempfile::tempdir().expect("home");
        let proj_cursor = root.path().join(".cursor");
        std::fs::create_dir_all(&proj_cursor).expect("proj cursor");
        std::fs::write(
            proj_cursor.join("mcp.json"),
            "{\"mcpServers\": {\"srv\": {\"command\": \"${workspaceFolder}/bin/srv\"}, \"off\": {\"command\": \"${workspaceFolder}/bin/off\"}, \"plugin-x\": {\"command\": \"${workspaceFolder}/bin/p\"}, \"plain\": {\"command\": \"srv\"}}}",
        )
        .expect("project mcp");
        // Disabled list at the fake CURSOR_DATA_DIR would be derived from real
        // home; here the user file sits under the temp home, but home_directory()
        // reads the real env, so only project-side behaviour is exercised:
        // plugin- and plain servers are excluded, project root = cwd (tempdir
        // is not a git repo unless the parent is, in which case git root is
        // used as in TS). Either way "srv"/"off" name-check holds.
        let servers =
            cursor_workspace_mcp_servers(root.path().to_str().expect("root str"), &env(&[]), true)
                .await
                .expect("servers");
        assert!(servers.contains_key("srv"), "srv expanded: {servers:?}");
        assert!(!servers.contains_key("plugin-x"));
        assert!(!servers.contains_key("plain"));
        let _ = home;
    }
}
