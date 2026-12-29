//! The agent asset RPCs (`server.listAgentAssets` and its five edits) over `AgentAssetsScanner`:
//! the handlers at `WS_METHODS.serverListAgentAssets` and below in apps/server/src/ws.ts.
//!
//! `skill_library` reads frontmatter line by line where Node parses YAML, and sorts with a fixed
//! `en-US` collator. A request is answered only when both give what Node gives for every file in
//! the listing. An edit is checked before it runs, because a request handed back after the edit
//! would run it twice.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use ortres_fs::collation::ascii_sortable;
use ortres_paths::normalize_project_path_for_comparison;
use ortres_protocol::Failure;
use regex::Regex;
use serde_json::{Value, json};

use super::agent_assets_scanner::is_offered_skill_directory::{
    AgentAssetsError, AgentAssetsScanner, ProjectShells,
};
use super::agent_assets_scanner::{
    AgentAssetsProjectRoot, AgentAssetsResult, AgentAssetsScanInput, scan_agent_assets,
};
use super::skill_library::{SKILL_FILE_NAME, TURN_LOST, parse_skill_frontmatter};
use crate::methods::{HandBack, hand_back_because, is_untrimmed};
use crate::node_calls::NodeCalls;
use crate::shared_file_turn::{SharedFileTurn, SharedFiles, take_turn};

pub const LIST_AGENT_ASSETS: &str = "server.listAgentAssets";
pub const INSTALL_AGENT_SKILL: &str = "server.installAgentSkill";
pub const REMOVE_AGENT_SKILL: &str = "server.removeAgentSkill";
pub const UPDATE_AGENT_SKILL: &str = "server.updateAgentSkill";
pub const REMOVE_AGENT_MCP_SERVER: &str = "server.removeAgentMcpServer";
pub const SET_AGENT_MCP_SERVER_ENABLED: &str = "server.setAgentMcpServerEnabled";

/// Names a plain object inherits, which Node's `sectionRecord[name]` would read through.
const INHERITED: [&str; 12] = [
    "constructor",
    "__proto__",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "toString",
    "valueOf",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];

/// Where Node's scanner looks, and the projects it knows.
#[derive(Clone)]
pub struct AgentAssetsHost {
    /// `os.homedir()` of the Node server.
    pub home: String,
    /// `<data directory>/library` of the Node server (`Marketplace::library_dir`), which also
    /// follows an `ORTRES_LEGACY_HOME` only Node's process sees.
    pub library_dir: String,
    pub db: Arc<crate::db::Store>,
    /// Node, when it runs beside this server and edits the same library.
    pub node: Option<Arc<NodeCalls>>,
}

fn unsupported() -> Failure {
    hand_back_because(HandBack::Unsupported)
}

fn text<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload
        .get(key)?
        .as_str()
        .filter(|text| !text.is_empty() && is_untrimmed(text))
}

fn requested_roots(payload: &Value) -> Option<Vec<AgentAssetsProjectRoot>> {
    let Some(roots) = payload.get("projectRoots") else {
        return Some(Vec::new());
    };
    roots
        .as_array()?
        .iter()
        .map(|root| {
            Some(AgentAssetsProjectRoot {
                path: text(root, "path")?.to_string(),
                title: text(root, "title")?.to_string(),
            })
        })
        .collect()
}

/// An absolute path that `NodePath.join` and `NodePath.resolve` leave as it is.
fn is_plain_path(path: &str) -> bool {
    if !Path::new(path).is_absolute() || (cfg!(windows) && path.contains('/')) {
        return false;
    }
    let body = if cfg!(windows) {
        path.trim_start_matches(r"\\?\").trim_start_matches(r"\\")
    } else {
        path
    };
    let Some((_, rest)) = body.split_once(MAIN_SEPARATOR) else {
        return false;
    };
    rest.is_empty()
        || rest.split(MAIN_SEPARATOR).all(|segment| {
            !matches!(segment, "" | "." | "..") && !(cfg!(windows) && segment.ends_with(['.', ' ']))
        })
}

/// The method's input struct in packages/contracts/src/agentAssets.ts; anything it would reject or
/// rewrite goes to Node.
pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    let has = |key: &str| text(payload, key).is_some();
    let directory = || text(payload, "directory").is_some_and(is_plain_path);
    let server = || text(payload, "name").is_some_and(|name| !INHERITED.contains(&name));
    payload.is_object()
        && requested_roots(payload).is_some()
        && match tag {
            LIST_AGENT_ASSETS => true,
            INSTALL_AGENT_SKILL => directory(),
            REMOVE_AGENT_SKILL => has("slug"),
            UPDATE_AGENT_SKILL => has("slug") && directory(),
            REMOVE_AGENT_MCP_SERVER => server(),
            SET_AGENT_MCP_SERVER_ENABLED => {
                server() && payload.get("enabled").is_some_and(Value::is_boolean)
            }
            _ => false,
        }
}

/// The answer to one of the six methods. `payload` passed [`is_valid_input`].
pub async fn answer(tag: &str, host: &AgentAssetsHost, payload: Value) -> Result<Value, Failure> {
    let requested = requested_roots(&payload)
        .filter(|_| is_valid_input(tag, &payload))
        .ok_or_else(|| hand_back_because(HandBack::Gate))?;
    let needs_projects =
        !requested.is_empty() || matches!(tag, INSTALL_AGENT_SKILL | UPDATE_AGENT_SKILL);
    let projects = if needs_projects {
        let db = host.db.clone();
        tokio::task::spawn_blocking(move || db.read(project_roots))
            .await
            .map_err(|join| Failure::Die(json!(join.to_string())))?
            .ok_or_else(|| hand_back_because(HandBack::Db))?
    } else {
        Vec::new()
    };
    let scan = Scan::new(host, projects, requested)?;
    if tag == LIST_AGENT_ASSETS {
        let result = scan.run().await;
        scan.check(&result).await?;
        return encode(&result);
    }
    let edit = Edit::read(tag, &payload).ok_or_else(|| hand_back_because(HandBack::Gate))?;
    let node = host.node.clone();
    // Node finishes an edit whose request is interrupted, so this one has its own task.
    tokio::spawn(async move {
        // Edits read, change and write whole files that Node and the marketplace also write.
        let turn = take_turn(node.as_ref(), SharedFiles::Library)
            .await
            .ok_or_else(|| hand_back_because(HandBack::Lease))?;
        let edited = scan.edit(edit, &turn).await;
        turn.release().await;
        edited
    })
    .await
    .map_err(|join| Failure::Die(json!(join.to_string())))?
}

/// `ProjectStore.listShells`, as the scanner reads it. `None` where Node might answer differently.
fn project_roots(connection: &rusqlite::Connection) -> Option<Vec<AgentAssetsProjectRoot>> {
    crate::project_shells::list_shells(connection, None)?
        .iter()
        .map(|shell| {
            Some(AgentAssetsProjectRoot {
                path: shell.get("workspaceRoot")?.as_str()?.to_string(),
                title: shell.get("title")?.as_str()?.to_string(),
            })
        })
        .collect()
}

fn encode(result: &AgentAssetsResult) -> Result<Value, Failure> {
    serde_json::to_value(result).map_err(|_| unsupported())
}

/// The scanner's own refusals. Any other failure is the file system's, which Node words its own
/// way, unless it is not to be asked: the edit had begun to write, and Node would run it a second
/// time, or there is no Node.
fn failure(error: AgentAssetsError, is_final: bool) -> Failure {
    let detail = &error.detail;
    let refused = [
        "That folder was not offered by this environment.",
        "That is the library copy itself.",
        "No skill named ",
        "Could not remove ",
        "No MCP server named ",
        "The library's mcp.json is unreadable",
        TURN_LOST,
    ]
    .iter()
    .any(|start| detail.starts_with(start))
        || detail.ends_with(" already exists. Replace it or remove it first.");
    if refused || is_final {
        Failure::Fail(json!({ "_tag": "AgentAssetsError", "detail": detail }))
    } else {
        hand_back_because(HandBack::Io)
    }
}

enum Edit {
    Install { directory: String },
    Remove { slug: String },
    Update { slug: String, directory: String },
    RemoveServer { name: String },
    EnableServer { name: String, enabled: bool },
}

impl Edit {
    fn read(tag: &str, payload: &Value) -> Option<Self> {
        let get = |key: &str| text(payload, key).map(str::to_string);
        Some(match tag {
            INSTALL_AGENT_SKILL => Self::Install {
                directory: get("directory")?,
            },
            REMOVE_AGENT_SKILL => Self::Remove { slug: get("slug")? },
            UPDATE_AGENT_SKILL => Self::Update {
                slug: get("slug")?,
                directory: get("directory")?,
            },
            REMOVE_AGENT_MCP_SERVER => Self::RemoveServer { name: get("name")? },
            SET_AGENT_MCP_SERVER_ENABLED => Self::EnableServer {
                name: get("name")?,
                enabled: payload.get("enabled")?.as_bool()?,
            },
            _ => return None,
        })
    }
}

/// The projects as they were when the request began.
struct Projects(Vec<AgentAssetsProjectRoot>);

impl ProjectShells for Projects {
    fn list_shells(
        &self,
    ) -> std::pin::Pin<Box<dyn Future<Output = Vec<AgentAssetsProjectRoot>> + Send + '_>> {
        Box::pin(std::future::ready(self.0.clone()))
    }
}

struct Scan {
    /// No Node to agree with, so what was read here is the answer.
    is_alone: bool,
    home: String,
    data_directory: String,
    projects: Vec<AgentAssetsProjectRoot>,
    requested: Vec<AgentAssetsProjectRoot>,
    /// The environment's own spelling of each requested project.
    listed: Vec<AgentAssetsProjectRoot>,
}

impl Scan {
    fn new(
        host: &AgentAssetsHost,
        projects: Vec<AgentAssetsProjectRoot>,
        requested: Vec<AgentAssetsProjectRoot>,
    ) -> Result<Self, Failure> {
        let library = Path::new(&host.library_dir);
        let data_directory = library
            .parent()
            .filter(|_| library.file_name().is_some_and(|name| name == "library"))
            .and_then(Path::to_str)
            .ok_or_else(unsupported)?
            .to_string();
        let is_alone = host.node.as_ref().is_some_and(|node| node.answers_here());
        let plain = [host.home.as_str(), &data_directory]
            .into_iter()
            .chain(projects.iter().map(|project| project.path.as_str()))
            .all(is_plain_path);
        if !plain && !is_alone {
            return Err(unsupported());
        }
        let listed = requested
            .iter()
            .filter_map(|root| {
                let path = normalize_project_path_for_comparison(&root.path);
                projects
                    .iter()
                    .rev()
                    .find(|project| normalize_project_path_for_comparison(&project.path) == path)
            })
            .cloned()
            .collect();
        Ok(Self {
            is_alone,
            home: host.home.clone(),
            data_directory,
            projects,
            requested,
            listed,
        })
    }

    /// The scan `AgentAssetsScanner::scan` runs. Making a scanner also links the library into
    /// `~/.agents/skills`, which a read must not do.
    async fn run(&self) -> AgentAssetsResult {
        scan_agent_assets(AgentAssetsScanInput {
            home_directory: self.home.clone(),
            data_directory: Some(self.data_directory.clone()),
            now: crate::provider::unavailable_provider_snapshot::now_iso(),
            project_roots: Some(self.listed.clone()),
        })
        .await
    }

    async fn edit(self, edit: Edit, turn: &SharedFileTurn) -> Result<Value, Failure> {
        self.check(&self.run().await).await?;
        match &edit {
            Edit::Install { directory } | Edit::Update { directory, .. } => {
                self.check_source(directory).await?;
            }
            _ => {}
        }
        if !turn.is_held() {
            return Err(hand_back_because(HandBack::Lease));
        }
        let scanner = AgentAssetsScanner::make(
            Some(self.home),
            Some(self.data_directory),
            Arc::new(Projects(self.projects)),
        )
        .await;
        let is_alone = self.is_alone;
        let wrote = Arc::new(AtomicBool::new(false));
        let (still_held, writes) = (turn.still_held(), Arc::clone(&wrote));
        // Asked right before each write.
        let scanner = scanner.under(Arc::new(move || {
            let held = still_held();
            writes.fetch_or(held, Ordering::SeqCst);
            held
        }));
        let roots = &self.requested;
        let result = match &edit {
            Edit::Install { directory } => scanner.install_skill(directory, roots).await,
            Edit::Remove { slug } => scanner.remove_skill(slug, roots).await,
            Edit::Update { slug, directory } => scanner.update_skill(slug, directory, roots).await,
            Edit::RemoveServer { name } => scanner.remove_mcp_server(name, roots).await,
            Edit::EnableServer { name, enabled } => {
                scanner.set_mcp_server_enabled(name, *enabled, roots).await
            }
        };
        let result =
            result.map_err(|error| failure(error, is_alone || wrote.load(Ordering::SeqCst)));
        encode(&result?)
    }

    /// Whether Node would read the same listing from the same files.
    async fn check(&self, result: &AgentAssetsResult) -> Result<(), Failure> {
        if self.is_alone {
            return Ok(());
        }
        let names = (result.skills.iter().map(|skill| &skill.name))
            .chain(result.mcp_servers.iter().map(|server| &server.name));
        if !names.into_iter().all(|name| ascii_sortable(name)) {
            return Err(hand_back_because(HandBack::Locale));
        }
        let skills_encode = result.skills.iter().all(|skill| {
            [&skill.name, &skill.slug, &skill.directory, &skill.source]
                .into_iter()
                .chain(&skill.description)
                .all(|text| encodes(text))
        });
        let servers_encode = result.mcp_servers.iter().all(|server| {
            [&server.name, &server.source, &server.path]
                .into_iter()
                .chain(&server.transport)
                .chain(&server.command)
                .chain(&server.url)
                .all(|text| encodes(text))
        });
        if !skills_encode || !servers_encode {
            return Err(unsupported());
        }
        for skill in &result.skills {
            let contents = tokio::fs::read(Path::new(&skill.directory).join(SKILL_FILE_NAME)).await;
            if !contents.is_ok_and(|contents| reads_alike(&contents)) {
                return Err(unsupported());
            }
        }
        for (path, comments) in self.config_files() {
            if let Ok(contents) = tokio::fs::read(&path).await
                && !config_reads_alike(&contents, comments)
            {
                return Err(unsupported());
            }
        }
        Ok(())
    }

    /// Every MCP configuration file the scan reads, and whether it may hold comments.
    fn config_files(&self) -> Vec<(PathBuf, bool)> {
        let home = Path::new(&self.home);
        let config = home.join(".config");
        let mut files = vec![
            (
                Path::new(&self.data_directory)
                    .join("library")
                    .join("mcp.json"),
                false,
            ),
            (config.join("kilo").join("kilo.jsonc"), true),
            (config.join("opencode").join("opencode.json"), true),
            (home.join(".claude.json"), true),
        ];
        files.extend(
            self.listed
                .iter()
                .map(|root| (Path::new(&root.path).join(".mcp.json"), false)),
        );
        files
    }

    /// The folders whose children `isOfferedSkillDirectory` accepts.
    fn offered_parents(&self) -> Vec<PathBuf> {
        let home = Path::new(&self.home);
        let config = home.join(".config");
        let mut parents = vec![
            Path::new(&self.data_directory)
                .join("library")
                .join("skills"),
            config.join("kilo").join("skills"),
            config.join("opencode").join("skills"),
            home.join(".agents").join("skills"),
            home.join(".claude").join("skills"),
        ];
        parents.extend(
            self.projects
                .iter()
                .map(|project| Path::new(&project.path).join(".claude").join("skills")),
        );
        parents
    }

    /// Whether Node would import the skill in `directory` under the same name and list it alike.
    /// A folder the environment does not offer is never read; the scanner refuses it.
    async fn check_source(&self, directory: &str) -> Result<(), Failure> {
        if self.is_alone {
            return Ok(());
        }
        let directory = Path::new(directory);
        let comparable =
            |path: &Path| normalize_project_path_for_comparison(&path.to_string_lossy());
        let Some(parent) = directory.parent().map(comparable) else {
            return Ok(());
        };
        if !self
            .offered_parents()
            .iter()
            .any(|offered| comparable(offered) == parent)
        {
            return Ok(());
        }
        let Ok(contents) = tokio::fs::read(directory.join(SKILL_FILE_NAME)).await else {
            return Ok(());
        };
        if !reads_alike(&contents) {
            return Err(unsupported());
        }
        let frontmatter = parse_skill_frontmatter(&String::from_utf8_lossy(&contents));
        let named = frontmatter.name.as_deref();
        if !named.is_none_or(ascii_sortable) {
            return Err(hand_back_because(HandBack::Locale));
        }
        if named.is_some_and(|name| !encodes(name))
            || frontmatter
                .description
                .is_some_and(|description| !encodes(&description))
        {
            return Err(unsupported());
        }
        Ok(())
    }
}

/// A `TrimmedNonEmptyString` that encodes as it is. One cut at the 200th unit may end in a space
/// or in half a surrogate pair.
fn encodes(text: &str) -> bool {
    !text.is_empty() && is_untrimmed(text) && !text.contains('\u{fffd}')
}

/// Whether both readers find the same servers in a configuration file.
fn config_reads_alike(contents: &[u8], comments: bool) -> bool {
    static HALF_PAIR: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"\\u[dD][89a-fA-F]").ok());
    let Ok(text) = std::str::from_utf8(contents) else {
        return false;
    };
    let parses = serde_json::from_str::<Value>(text).is_ok();
    if !comments {
        return parses;
    }
    // Rust ends a `//` comment only at `\n`, and rejects the half surrogate pairs JavaScript
    // writes when it cuts a string.
    !text.contains(['\u{2028}', '\u{2029}'])
        && !text.replace("\r\n", "\n").contains('\r')
        && (parses
            || HALF_PAIR
                .as_ref()
                .is_some_and(|half_pair| !half_pair.is_match(text)))
}

/// Whether `parse_skill_frontmatter` reads a SKILL.md like Node's YAML parser: every line of the
/// frontmatter is a plain or simply quoted `key: value`, a flat list or map below a key, or an
/// evenly indented block scalar.
fn reads_alike(contents: &[u8]) -> bool {
    static FRONTMATTER: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?s)^---\r?\n(.*?)\r?\n---(?:\r?\n|$)").ok());
    let Ok(contents) = std::str::from_utf8(contents) else {
        return false;
    };
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    if contents.starts_with('\u{feff}') {
        return false;
    }
    let Some(pattern) = FRONTMATTER.as_ref() else {
        return false;
    };
    let Some(yaml) = pattern.captures(contents).and_then(|found| found.get(1)) else {
        return true;
    };
    is_flat_yaml(&yaml.as_str().replace("\r\n", "\n"))
}

fn is_flat_yaml(yaml: &str) -> bool {
    if yaml.chars().any(|character| {
        (character.is_control() && character != '\n')
            || matches!(character, '\u{2028}' | '\u{2029}' | '\u{feff}')
    }) {
        return false;
    }
    let mut keys = Vec::new();
    // The indent and kind of the lines below the last key, once it has any.
    let mut nested: Option<(usize, bool)> = None;
    let mut nested_keys = Vec::new();
    let mut opens_block = false;
    // Inside a block scalar, with its indent once a line has shown it.
    let mut scalar: Option<Option<usize>> = None;
    for line in yaml.split('\n') {
        if let Some(seen) = &mut scalar {
            if line.is_empty() {
                continue;
            }
            let body = line.trim_start_matches(' ');
            let indent = line.len() - body.len();
            if indent > 0 {
                if body.is_empty() || *seen.get_or_insert(indent) != indent {
                    return false;
                }
                continue;
            }
            scalar = None;
        }
        let body = line.trim_start_matches(' ');
        let indent = line.len() - body.len();
        if body.is_empty() || (indent == 0 && body.starts_with('#')) {
            continue;
        }
        let item = body.strip_prefix("- ");
        if indent == 0 && item.is_none() {
            let Some((key, value)) = key_value(body) else {
                return false;
            };
            let block_scalar = matches!(value, ">" | ">-" | "|" | "|-");
            if keys.contains(&key)
                || !(block_scalar || is_plain_value(value, matches!(key, "name" | "description")))
            {
                return false;
            }
            scalar = block_scalar.then_some(None);
            keys.push(key);
            opens_block = value.is_empty() && !matches!(key, "name" | "description");
            nested = None;
            nested_keys.clear();
            continue;
        }
        if !opens_block || nested.is_some_and(|block| block != (indent, item.is_some())) {
            return false;
        }
        nested = Some((indent, item.is_some()));
        let plain = match item {
            Some(item) => !item.is_empty() && is_plain_value(item, false),
            None => key_value(body).is_some_and(|(key, value)| {
                let new = !nested_keys.contains(&key);
                nested_keys.push(key);
                new && !value.is_empty() && is_plain_value(value, false)
            }),
        };
        if !plain {
            return false;
        }
    }
    true
}

fn key_value(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once(':')?;
    let is_key = key.starts_with(|first: char| first.is_ascii_alphabetic())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    let value = if value.is_empty() {
        value
    } else {
        value.strip_prefix(' ')?.trim_matches(' ')
    };
    is_key.then_some((key, value))
}

/// A value on its key's line that YAML and the line reader take alike. `text` values must also be
/// strings to YAML, because Node ignores a name that is a number.
fn is_plain_value(value: &str, text: bool) -> bool {
    let is_quote = |character: char| matches!(character, '"' | '\'');
    let edges = |inner: &str| {
        !inner.starts_with(is_quote) && !inner.ends_with(is_quote) && inner.trim() == inner
    };
    if value.is_empty() {
        return true;
    }
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote) {
            return rest
                .strip_suffix(quote)
                .is_some_and(|inner| !inner.contains([quote, '\\']) && edges(inner));
        }
    }
    if let Some(list) = value.strip_prefix('[') {
        return !text
            && list.strip_suffix(']').is_some_and(|items| {
                items.split(',').all(|item| {
                    let item = item.trim_matches(' ');
                    item.starts_with(|first: char| first.is_ascii_alphabetic())
                        && item.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b'-' | b'_')
                        })
                })
            });
    }
    let is_string = value.starts_with(char::is_alphabetic)
        && !["true", "false", "null"].contains(&value.to_ascii_lowercase().as_str());
    (is_string || (!text && value.starts_with(|first: char| first.is_ascii_alphanumeric())))
        && !value.contains(": ")
        && !value.contains(" #")
        && !value.ends_with(':')
        && edges(value)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeMap;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::shared_file_turn::tests::FakeNode;

    const METHODS: [&str; 6] = [
        LIST_AGENT_ASSETS,
        INSTALL_AGENT_SKILL,
        REMOVE_AGENT_SKILL,
        UPDATE_AGENT_SKILL,
        REMOVE_AGENT_MCP_SERVER,
        SET_AGENT_MCP_SERVER_ENABLED,
    ];

    fn golden(method: &str, file: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/golden")
            .join(method)
            .join(file);
        std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path:?}: {error}"))
    }

    fn each_text(value: &Value, change: &dyn Fn(&str) -> String) -> Value {
        match value {
            Value::String(text) => json!(change(text)),
            Value::Array(items) => items.iter().map(|item| each_text(item, change)).collect(),
            Value::Object(fields) => fields
                .iter()
                .map(|(key, value)| (key.clone(), each_text(value, change)))
                .collect(),
            other => other.clone(),
        }
    }

    /// The recorded folder, with `<root>/a/b` in the fixtures standing for a path in it.
    struct Fixture {
        _temp: tempfile::TempDir,
        root: String,
        projects: Vec<AgentAssetsProjectRoot>,
        host: AgentAssetsHost,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().to_string_lossy().into_owned();
            let tree: Value =
                serde_json::from_str(&golden(LIST_AGENT_ASSETS, "tree.json")).unwrap();
            for (path, contents) in tree["files"].as_object().unwrap() {
                write(&temp.path().join(path), contents.as_str().unwrap());
            }
            let join = |path: &str| {
                let parts = path
                    .split('/')
                    .fold(temp.path().to_path_buf(), |all, part| all.join(part));
                parts.to_string_lossy().into_owned()
            };
            let mut fixture = Self {
                host: AgentAssetsHost {
                    home: join("home"),
                    library_dir: join("home/.ortres/library"),
                    db: Arc::new(crate::db::Store::new(temp.path().join("no.sqlite"), 1)),
                    node: None,
                },
                projects: Vec::new(),
                root,
                _temp: temp,
            };
            fixture.projects = serde_json::from_value(fixture.local(&tree["projects"])).unwrap();
            fixture
        }

        fn local(&self, value: &Value) -> Value {
            each_text(value, &|text| match text.strip_prefix("<root>") {
                Some(rest) => {
                    format!(
                        "{}{}",
                        self.root,
                        rest.replace('/', std::path::MAIN_SEPARATOR_STR)
                    )
                }
                None => text.to_string(),
            })
        }

        fn shared(&self, value: &Value) -> Value {
            each_text(value, &|text| match text.strip_prefix(&self.root) {
                Some(rest) => format!("<root>{}", rest.replace('\\', "/")),
                None => text.to_string(),
            })
        }

        fn path(&self, path: &str) -> PathBuf {
            PathBuf::from(
                self.local(&json!(format!("<root>/{path}")))
                    .as_str()
                    .unwrap(),
            )
        }

        /// `answer` past its database read.
        async fn call(&self, tag: &str, payload: &Value) -> Result<Value, Failure> {
            let payload = self.local(payload);
            assert!(is_valid_input(tag, &payload), "{tag} {payload}");
            let requested = requested_roots(&payload).unwrap();
            let scan = Scan::new(&self.host, self.projects.clone(), requested)?;
            let answer = if tag == LIST_AGENT_ASSETS {
                let result = scan.run().await;
                scan.check(&result).await?;
                encode(&result)?
            } else {
                let turn = take_turn(None, SharedFiles::Library).await.unwrap();
                scan.edit(Edit::read(tag, &payload).unwrap(), &turn).await?
            };
            Ok(self.shared(&answer))
        }

        /// Every file with its contents, and every link with its target.
        fn tree(&self) -> BTreeMap<String, String> {
            let mut tree = BTreeMap::new();
            let mut folders = vec![PathBuf::from(&self.root)];
            while let Some(folder) = folders.pop() {
                for entry in std::fs::read_dir(folder).unwrap() {
                    let entry = entry.unwrap();
                    let path = entry.path();
                    let kind = entry.file_type().unwrap();
                    let contents = if kind.is_symlink() {
                        let target = std::fs::read_link(&path).unwrap();
                        let target = target.to_string_lossy();
                        let target = target.trim_start_matches(r"\\?\").trim_end_matches('\\');
                        let target = self.shared(&json!(target));
                        format!("-> {}", target.as_str().unwrap())
                    } else if kind.is_dir() {
                        folders.push(path);
                        continue;
                    } else {
                        std::fs::read_to_string(&path).unwrap()
                    };
                    let name = path.strip_prefix(&self.root).unwrap().to_string_lossy();
                    tree.insert(name.replace('\\', "/"), contents);
                }
            }
            tree
        }
    }

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    /// Node's recorded answers to each method's cases, run in order on one folder, and the files
    /// it left behind.
    #[tokio::test]
    async fn matches_node_on_the_recorded_cases() {
        for method in METHODS {
            let fixture = Fixture::new();
            let cases: Vec<Value> = serde_json::from_str(&golden(method, "cases.json")).unwrap();
            let expected: Vec<Value> = golden(method, "node.ndjson")
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert!(!cases.is_empty());
            // Node links the library into `~/.agents/skills` when it starts.
            AgentAssetsScanner::make(
                Some(fixture.host.home.clone()),
                Some(fixture.path("home/.ortres").to_string_lossy().into_owned()),
                Arc::new(Projects(Vec::new())),
            )
            .await;
            assert_eq!(cases.len(), expected.len(), "{method}");
            for (case, want) in cases.iter().zip(&expected) {
                assert_eq!(case["name"], want["name"]);
                let exit = match fixture.call(method, &case["payload"]).await {
                    Ok(mut value) => {
                        let now = value["scannedAt"].take();
                        assert_eq!(
                            now.as_str().unwrap().len(),
                            "2026-01-01T00:00:00.000Z".len()
                        );
                        value["scannedAt"] = json!("<now>");
                        json!({ "ok": value })
                    }
                    Err(Failure::Fail(error)) => json!({ "err": error }),
                    Err(other) => panic!("{method} {}: {other:?}", case["name"]),
                };
                assert_eq!(exit, want["exit"], "{method} {}", case["name"]);
            }
            let after: BTreeMap<String, String> =
                serde_json::from_str(&golden(method, "tree-after.json")).unwrap();
            assert_eq!(fixture.tree(), after, "{method}");
        }
    }

    #[test]
    fn leaves_input_node_rejects_or_rewrites_to_node() {
        let folder = if cfg!(windows) { r"C:\a\b" } else { "/a/b" };
        assert!(is_valid_input(
            INSTALL_AGENT_SKILL,
            &json!({ "directory": folder })
        ));
        for (tag, payload) in [
            (LIST_AGENT_ASSETS, json!(null)),
            (LIST_AGENT_ASSETS, json!({ "projectRoots": null })),
            (
                LIST_AGENT_ASSETS,
                json!({ "projectRoots": [{ "path": "/a" }] }),
            ),
            (
                LIST_AGENT_ASSETS,
                json!({ "projectRoots": [{ "path": " /a", "title": "A" }] }),
            ),
            (INSTALL_AGENT_SKILL, json!({})),
            (INSTALL_AGENT_SKILL, json!({ "directory": "a/b" })),
            (
                INSTALL_AGENT_SKILL,
                json!({ "directory": format!("{folder}{MAIN_SEPARATOR}..") }),
            ),
            (REMOVE_AGENT_SKILL, json!({ "slug": "" })),
            (REMOVE_AGENT_SKILL, json!({ "slug": "alpha " })),
            (UPDATE_AGENT_SKILL, json!({ "slug": "alpha" })),
            (REMOVE_AGENT_MCP_SERVER, json!({ "name": 1 })),
            (REMOVE_AGENT_MCP_SERVER, json!({ "name": "toString" })),
            (SET_AGENT_MCP_SERVER_ENABLED, json!({ "name": "files" })),
            (
                SET_AGENT_MCP_SERVER_ENABLED,
                json!({ "name": "files", "enabled": "yes" }),
            ),
        ] {
            assert!(!is_valid_input(tag, &payload), "{tag} {payload}");
        }
    }

    /// Each of these is read differently by the ported scanner, so nothing may be answered, and
    /// an edit must not have started.
    #[tokio::test]
    async fn hands_back_before_editing_when_a_file_may_read_differently() {
        let folded = "---\nname: &x Folded\n---\n";
        for (file, contents) in [
            ("home/.ortres/library/skills/folded/SKILL.md", folded),
            (
                "home/.claude/skills/named/SKILL.md",
                "---\nname: Kỹ năng\n---\n",
            ),
            ("project/.claude/skills/folded/SKILL.md", folded),
            ("project/.mcp.json", "{ // comment\n}"),
            ("home/.claude.json", r#"{"history":"\ud83d"}"#),
        ] {
            let fixture = Fixture::new();
            write(&fixture.path(file), contents);
            let before = fixture.tree();
            let roots = json!([{ "path": "<root>/project", "title": "Demo" }]);
            let listed = fixture
                .call(LIST_AGENT_ASSETS, &json!({ "projectRoots": roots }))
                .await;
            let reason = if file.contains("named") {
                HandBack::Locale
            } else {
                HandBack::Unsupported
            };
            assert_eq!(listed, Err(hand_back_because(reason)), "{file}");
            let removed = fixture
                .call(
                    REMOVE_AGENT_SKILL,
                    &json!({ "slug": "alpha", "projectRoots": roots }),
                )
                .await;
            assert_eq!(removed, Err(hand_back_because(reason)), "{file}");
            assert_eq!(fixture.tree(), before, "{file}");
        }
    }

    #[tokio::test]
    async fn hands_back_a_source_skill_node_would_name_or_read_differently() {
        for (tag, contents) in [
            (INSTALL_AGENT_SKILL, "---\nname: |\n  Block\n---\n"),
            (
                UPDATE_AGENT_SKILL,
                "---\nname: One\ndescription: a: b\n---\n",
            ),
        ] {
            let fixture = Fixture::new();
            write(
                &fixture.path("project/.claude/skills/new/SKILL.md"),
                contents,
            );
            let before = fixture.tree();
            let answer = fixture
                .call(
                    tag,
                    &json!({ "slug": "alpha", "directory": "<root>/project/.claude/skills/new" }),
                )
                .await;
            assert_eq!(answer, Err(unsupported()), "{contents}");
            assert_eq!(fixture.tree(), before, "{contents}");
        }
    }

    #[tokio::test]
    async fn listing_does_not_link_the_library() {
        let fixture = Fixture::new();
        let before = fixture.tree();
        fixture.call(LIST_AGENT_ASSETS, &json!({})).await.unwrap();
        assert_eq!(fixture.tree(), before);
    }

    #[tokio::test]
    async fn leaves_a_request_that_needs_projects_to_node_without_a_database() {
        let fixture = Fixture::new();
        let roots = fixture.local(&json!([{ "path": "<root>/project", "title": "Demo" }]));
        assert_eq!(
            answer(
                LIST_AGENT_ASSETS,
                &fixture.host,
                json!({ "projectRoots": roots })
            )
            .await,
            Err(hand_back_because(HandBack::Db))
        );
        assert!(
            answer(LIST_AGENT_ASSETS, &fixture.host, json!({}))
                .await
                .is_ok()
        );
    }

    #[test]
    fn takes_only_frontmatter_both_readers_agree_on() {
        for yaml in [
            "",
            "name: Alpha",
            "name: 'Alpha'\ndescription: \"Uses a: b # c\"",
            "# note\nname: Alpha\n\nlicense: MIT",
            "name: Alpha\nallowed-tools:\n  - Read\n  - Bash(git log)",
            "name: Alpha\ntags:\n- one\nmetadata:\n  version: 2",
            "name: Alpha\nallowed-tools: [Read, Grep]\nversion: 1.2",
            "description: Kỹ năng thử",
            "description: >-\n  folded\n\n  more\nname: Alpha",
            "description: |\n  # text: kept",
            "metadata:\n  name: Other",
        ] {
            assert!(is_flat_yaml(yaml), "{yaml}");
        }
        for yaml in [
            "name: 12",
            "name: true",
            "name: 'it''s'",
            "name: \"a\\tb\"",
            "name: Say \"hi\"",
            "name:Alpha",
            "name: Alpha # note",
            "name: a: b",
            "name: &x Alpha",
            "name: [Alpha]",
            "name: Alpha\nname: Beta",
            "name: Alpha\n  more",
            "name:\n  nested: 1",
            "description: >-\n  folded\n    deeper",
            "description: >+\n  folded",
            "description: >-\n  folded\n  \nname: Alpha",
            "metadata:\n  a: 1\n    b: 2",
            "metadata:\n  a: 1\n  - b",
            "tags: [one,,two]",
            "tags: [one",
            "name: Alpha\n---\nx: 1",
            "name: Alpha\r",
            "just text",
        ] {
            assert!(!is_flat_yaml(yaml), "{yaml}");
        }
    }

    #[test]
    fn a_plain_path_is_absolute_and_already_normal() {
        let (plain, not): (&[&str], &[&str]) = if cfg!(windows) {
            (
                &[r"C:\", r"C:\a b\.c", r"\\host\share\a"],
                &[
                    "C:/a",
                    r"C:\a\",
                    r"C:\a\\b",
                    r"C:\a\..\b",
                    r"C:\a.",
                    r"a\b",
                    r"C:a",
                ],
            )
        } else {
            (
                &["/", "/a b/.c", "/a."],
                &["a/b", "/a/", "/a//b", "/a/../b"],
            )
        };
        for path in plain {
            assert!(is_plain_path(path), "{path}");
        }
        for path in not {
            assert!(!is_plain_path(path), "{path}");
        }
    }

    #[test]
    fn hands_back_a_file_error_only_before_the_first_write() {
        let error = || AgentAssetsError {
            detail: "Access is denied. (os error 5)".to_owned(),
        };
        assert_eq!(failure(error(), false), hand_back_because(HandBack::Io));
        let failed = json!({ "_tag": "AgentAssetsError", "detail": error().detail });
        assert_eq!(failure(error(), true), Failure::Fail(failed));
    }

    #[tokio::test]
    async fn an_edit_and_a_write_of_node_at_the_same_time_keep_both_changes() {
        let mut node = FakeNode::new();
        let mut fixture = Fixture::new();
        fixture.host.node = Some(Arc::clone(&node.calls));
        let config = fixture.path("home/.ortres/library/mcp.json");
        let read =
            || -> Value { serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap() };
        let payload = json!({ "name": "files", "enabled": false });
        let nodes_turn = Arc::clone(&node.library).lock_owned().await;
        let mut nodes = read();
        let mut editing = Box::pin(answer(
            SET_AGENT_MCP_SERVER_ENABLED,
            &fixture.host,
            payload.clone(),
        ));
        tokio::select! {
            _ = &mut editing => panic!("edited during Node's write"),
            () = node.saw("vcsWriteLease library") => {}
        }
        nodes["mcpServers"]["nodes"] = json!({ "command": "node" });
        std::fs::write(&config, nodes.to_string()).unwrap();
        drop(nodes_turn);
        editing.await.unwrap();
        assert_eq!(read()["mcpServers"]["files"]["disabled"], true);
        assert_eq!(read()["mcpServers"]["nodes"]["command"], "node");
        assert!(node.library.try_lock().is_ok());

        node.refuse(true);
        let refused = answer(SET_AGENT_MCP_SERVER_ENABLED, &fixture.host, payload).await;
        assert_eq!(refused, Err(hand_back_because(HandBack::Lease)));
    }
}
