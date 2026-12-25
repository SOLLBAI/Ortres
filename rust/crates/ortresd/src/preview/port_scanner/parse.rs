//! The pure parts of `PortScanner.ts`: URLs, process listings and the group a stop signals.

use std::collections::{HashMap, HashSet};

use indexmap::{IndexMap, IndexSet};
use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_shared::preview::is_loopback_host;
use reqwest::Url;
use serde_json::{Value, json};

use super::parse_port_from_lsof_name;
use crate::windows_tcp_listeners::WindowsTcpListener;

/// `AGENT_THREAD_ENV`: agents start with this set to their thread, and every job they start
/// inherits it.
pub const AGENT_THREAD_ENV: &str = "ORTRES_THREAD_ID";
/// `CONFIGURED_LOCAL_SERVER_URLS_MAX_ITEMS` and `PREVIEW_URL_MAX_LENGTH` in
/// packages/contracts/src/preview.ts.
pub const CONFIGURED_URLS_MAX_ITEMS: usize = 32;
pub const PREVIEW_URL_MAX_LENGTH: usize = 2_048;
/// `Number.MAX_SAFE_INTEGER`.
pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalOwner {
    pub thread_id: String,
    pub terminal_id: String,
}

/// `DiscoveredLocalServer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub url: String,
    pub process_name: Option<String>,
    pub pid: Option<i64>,
    pub terminal: Option<TerminalOwner>,
    /// The agent's thread. The outer `None` leaves the key out, as for a configured URL without
    /// a listener.
    pub agent: Option<Option<String>>,
}

impl Server {
    pub fn is_owned(&self) -> bool {
        self.terminal.is_some() || self.agent.as_ref().is_some_and(Option::is_some)
    }

    fn agent_thread(&self) -> Option<&String> {
        self.agent.as_ref().and_then(Option::as_ref)
    }

    fn listener(
        port: u16,
        process_name: Option<String>,
        pid: Option<i64>,
        owner: Option<&ServerOwner>,
    ) -> Self {
        let mut server = Self {
            host: "localhost".to_owned(),
            port,
            url: format!("http://localhost:{port}"),
            process_name,
            pid,
            terminal: None,
            agent: Some(None),
        };
        match owner {
            Some(ServerOwner::Terminal(terminal)) => server.terminal = Some(terminal.clone()),
            Some(ServerOwner::Agent(thread)) => server.agent = Some(Some(thread.clone())),
            None => {}
        }
        server
    }

    fn disown(&mut self) {
        self.terminal = None;
        self.agent = Some(None);
    }

    pub fn to_json(&self) -> Value {
        let mut server = json!({
            "host": self.host,
            "port": self.port,
            "url": self.url,
            "processName": self.process_name,
            "pid": self.pid,
            "terminal": self.terminal.as_ref().map(|terminal| json!({
                "threadId": terminal.thread_id,
                "terminalId": terminal.terminal_id,
            })),
        });
        if let (Some(agent), Some(fields)) = (&self.agent, server.as_object_mut()) {
            let agent = agent.as_ref().map(|thread| json!({ "threadId": thread }));
            fields.insert("agent".to_owned(), json!(agent));
        }
        server
    }

    /// Reads what `to_json` wrote.
    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |value: &Value, key: &str| value.get(key)?.as_str().map(str::to_owned);
        let terminal = match value.get("terminal")? {
            Value::Null => None,
            terminal => Some(TerminalOwner {
                thread_id: text(terminal, "threadId")?,
                terminal_id: text(terminal, "terminalId")?,
            }),
        };
        let agent = match value.get("agent") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(agent) => Some(Some(text(agent, "threadId")?)),
        };
        Some(Self {
            host: text(value, "host")?,
            port: u16::try_from(value.get("port")?.as_u64()?).ok()?,
            url: text(value, "url")?,
            process_name: text(value, "processName"),
            pid: value.get("pid")?.as_i64(),
            terminal,
            agent,
        })
    }
}

/// `serversEqual`.
pub fn servers_equal(left: &[Server], right: &[Server]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(a, b)| {
            a.host == b.host
                && a.port == b.port
                && a.url == b.url
                && a.process_name == b.process_name
                && a.pid == b.pid
                && a.terminal == b.terminal
                && a.agent_thread() == b.agent_thread()
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerOwner {
    Terminal(TerminalOwner),
    Agent(String),
}

pub type Owners = HashMap<i64, ServerOwner>;

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn parse_configured_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    let local = matches!(url.scheme(), "http" | "https") && is_loopback_host(url.host_str()?);
    local.then_some(url)
}

fn local_server_key(host: &str, port: u16) -> (String, u16) {
    let host = if is_loopback_host(host) {
        "loopback".to_owned()
    } else {
        host.to_lowercase()
    };
    (host, port)
}

/// The port of an http(s) URL.
fn url_port(url: &Url) -> u16 {
    url.port_or_known_default().unwrap_or(80)
}

fn web_probe_cache_key(url: &Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    url.into()
}

pub fn normalize_configured_urls(urls: &[String]) -> Vec<String> {
    let normalized: IndexSet<String> = urls
        .iter()
        .take(CONFIGURED_URLS_MAX_ITEMS)
        .filter(|raw| utf16_len(raw) <= PREVIEW_URL_MAX_LENGTH)
        .filter_map(|raw| parse_configured_url(raw))
        .filter(|url| url.as_str().len() <= PREVIEW_URL_MAX_LENGTH)
        .filter_map(|mut url| {
            if url.host_str() == Some("0.0.0.0") {
                url.set_host(Some("localhost")).ok()?;
            }
            Some(url.into())
        })
        .filter(|url: &String| url.len() <= PREVIEW_URL_MAX_LENGTH)
        .collect();
    normalized.into_iter().collect()
}

#[derive(Debug, Default)]
pub struct WebProbeSnapshot {
    pub discovered: Vec<Server>,
    /// By the cache key of the configured URL.
    pub configured: HashMap<String, Server>,
}

fn by_port(servers: impl IntoIterator<Item = Server>) -> Vec<Server> {
    let mut servers: Vec<Server> = servers.into_iter().collect();
    servers.sort_by_key(|server| server.port);
    servers
}

/// `projectWebProbeSnapshot`: what one subscriber sees of a scan for all of them.
pub fn project_web_probe_snapshot(
    snapshot: &WebProbeSnapshot,
    configured_urls: &[String],
) -> Vec<Server> {
    let mut visible: IndexMap<(String, u16), Server> = IndexMap::new();
    let mut first_configured = HashMap::new();
    for raw in normalize_configured_urls(configured_urls) {
        let Ok(url) = Url::parse(&raw) else { continue };
        let key = local_server_key(url.host_str().unwrap_or_default(), url_port(&url));
        first_configured
            .entry(key.clone())
            .or_insert_with(|| raw.clone());
        if visible.contains_key(&key) {
            continue;
        }
        if let Some(configured) = snapshot.configured.get(&web_probe_cache_key(&url)) {
            let server = Server {
                url: raw,
                ..configured.clone()
            };
            visible.insert(key, server);
        }
    }
    // An owned listener whose configured check failed still opens at this caller's configured URL.
    for server in &snapshot.discovered {
        let key = local_server_key(&server.host, server.port);
        let configured_url = first_configured.get(&key);
        visible.entry(key).or_insert_with(|| Server {
            url: configured_url.unwrap_or(&server.url).clone(),
            ..server.clone()
        });
    }
    by_port(visible.into_values())
}

pub struct WebProbeGroup {
    pub server: Server,
    pub url: String,
    pub configured_key: String,
}

/// `makeWebProbeGroups`: one request for each configured resource.
pub fn make_web_probe_groups(servers: &[Server], configured_urls: &[String]) -> Vec<WebProbeGroup> {
    let by_key: HashMap<_, _> = servers
        .iter()
        .map(|server| (local_server_key(&server.host, server.port), server))
        .collect();
    let mut resources = HashSet::new();
    configured_urls
        .iter()
        .filter_map(|raw| {
            let url = Url::parse(raw).ok()?;
            let host = url.host_str()?;
            let port = url_port(&url);
            let configured_key = web_probe_cache_key(&url);
            if !resources.insert(configured_key.clone()) {
                return None;
            }
            let server = by_key
                .get(&local_server_key(host, port))
                .map(|server| (*server).clone());
            Some(WebProbeGroup {
                server: server.unwrap_or_else(|| Server {
                    host: host.to_owned(),
                    port,
                    url: raw.clone(),
                    process_name: None,
                    pid: None,
                    terminal: None,
                    agent: None,
                }),
                url: raw.clone(),
                configured_key,
            })
        })
        .collect()
}

/// `Number.parseInt(text, 10)` where only a positive process id counts.
fn parse_pid(text: &str) -> Option<i64> {
    let text = js_trim(text);
    let text = text.strip_prefix('+').unwrap_or(text);
    let end = text
        .find(|digit: char| !digit.is_ascii_digit())
        .unwrap_or(text.len());
    text[..end].parse().ok().filter(|pid| *pid > 0)
}

/// `parseLsofOutput`.
pub fn parse_lsof_output(raw: &str, owners: &Owners) -> Vec<Server> {
    let mut seen: IndexMap<u16, Server> = IndexMap::new();
    let mut pid = None;
    let mut process_name = None;
    for line in raw.split('\n') {
        if let Some(value) = line.strip_prefix('p') {
            pid = parse_pid(value);
            process_name = None;
        } else if let Some(value) = line.strip_prefix('c') {
            process_name = Some(js_trim(value).to_owned()).filter(|name| !name.is_empty());
        } else if let Some(port) = line.strip_prefix('n').and_then(parse_port_from_lsof_name) {
            let owner = pid.and_then(|pid| owners.get(&pid));
            add_listener(&mut seen, port, owner, || (process_name.clone(), pid));
        }
    }
    by_port(seen.into_values())
}

/// A second process on a port hides who the page belongs to, unless it is owned as well.
fn add_listener(
    seen: &mut IndexMap<u16, Server>,
    port: u16,
    owner: Option<&ServerOwner>,
    process: impl FnOnce() -> (Option<String>, Option<i64>),
) {
    if let Some(existing) = seen.get_mut(&port) {
        if owner.is_none() {
            existing.disown();
        }
        return;
    }
    let (process_name, pid) = process();
    seen.insert(port, Server::listener(port, process_name, pid, owner));
}

/// `lsofProcessIds`: processes with a loopback or wildcard listener in `lsof -F pcn` output.
pub fn lsof_process_ids(raw: &str) -> Vec<i64> {
    let mut pids = IndexSet::new();
    let mut pid = None;
    for line in raw.split('\n') {
        if let Some(value) = line.strip_prefix('p') {
            pid = parse_pid(value);
        } else if let (Some(value), Some(pid)) = (line.strip_prefix('n'), pid)
            && parse_port_from_lsof_name(value).is_some()
        {
            pids.insert(pid);
        }
    }
    pids.into_iter().collect()
}

/// `discoveredWindowsListeners`.
pub fn discovered_windows_listeners(
    listeners: &[WindowsTcpListener],
    owners: &Owners,
) -> Vec<Server> {
    let mut seen = IndexMap::new();
    for listener in listeners {
        let pid = listener.pid.map(i64::from);
        let owner = pid.and_then(|pid| owners.get(&pid));
        add_listener(&mut seen, listener.port, owner, || (None, pid));
    }
    by_port(seen.into_values())
}

/// A listener of `/proc/net/tcp` and the process that holds it, when it was found.
pub struct ProcListener {
    pub port: u16,
    pub holder: Option<(i64, Option<String>)>,
}

/// The end of `scanProcListeners`. A port whose first socket has no known holder takes the next
/// one's, but stays unowned.
pub fn discovered_proc_listeners(listeners: Vec<ProcListener>, owners: &Owners) -> Vec<Server> {
    let mut seen: IndexMap<u16, Server> = IndexMap::new();
    for ProcListener { port, holder } in listeners {
        let owner = holder.as_ref().and_then(|(pid, _)| owners.get(pid));
        let known_pid = seen.get(&port).map(|existing| existing.pid.is_some());
        if let (Some(false), Some((pid, name))) = (known_pid, &holder) {
            seen.insert(port, Server::listener(port, name.clone(), Some(*pid), None));
            continue;
        }
        add_listener(&mut seen, port, owner, || match holder {
            Some((pid, name)) => (name, Some(pid)),
            None => (None, None),
        });
    }
    by_port(seen.into_values())
}

/// Whether this is the header of a `/proc/net/tcp` table.
pub fn is_proc_net_tcp_table(raw: &str) -> bool {
    let mut rest = raw;
    for (index, names) in [
        &["sl"][..],
        &["local_address"],
        &["rem_address", "remote_address"],
        &["st"],
    ]
    .into_iter()
    .enumerate()
    {
        let trimmed = rest.trim_start_matches(is_js_space);
        if index > 0 && trimmed.len() == rest.len() {
            return false;
        }
        let Some(after) = names.iter().find_map(|name| trimmed.strip_prefix(name)) else {
            return false;
        };
        rest = after;
    }
    rest.starts_with(is_js_space)
}

/// `parseTasklistProcessName`.
pub fn parse_tasklist_process_name(raw: &str, pid: i64) -> Option<String> {
    raw.split('\n')
        .find_map(|line| {
            let (name, rest) = js_trim(line).strip_prefix('"')?.split_once("\",\"")?;
            let (id, _) = rest.split_once('"')?;
            if name.contains('"') || !is_digits(id) || id.parse() != Ok(pid) {
                return None;
            }
            let end = name.len().saturating_sub(4);
            let is_exe = name
                .get(end..)
                .is_some_and(|end| end.eq_ignore_ascii_case(".exe"));
            Some(if is_exe { &name[..end] } else { name }.to_owned())
        })
        .filter(|name| !name.is_empty())
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// `AGENT_THREAD_ASSIGNMENT`.
fn agent_thread_assignment(text: &str) -> Option<&str> {
    let assignment = format!("{AGENT_THREAD_ENV}=");
    text.match_indices(&assignment).find_map(|(index, _)| {
        if text[..index]
            .chars()
            .next_back()
            .is_some_and(|before| !is_js_space(before))
        {
            return None;
        }
        let value = &text[index + assignment.len()..];
        let value = &value[..value.find(is_js_space).unwrap_or(value.len())];
        (!value.is_empty()).then_some(value)
    })
}

/// `DEVTOOLS_PORT_ARGUMENT`: a browser an agent's tool drives listens only for DevTools, which is
/// not a page to preview.
pub fn has_devtools_port(command: &str) -> bool {
    command
        .match_indices("--remote-debugging-port=")
        .any(|(index, _)| {
            command[..index]
                .chars()
                .next_back()
                .is_none_or(|before| before == '\0' || is_js_space(before))
        })
}

/// `parseProcEnvironThread`.
pub fn parse_proc_environ_thread(raw: &str) -> Option<String> {
    let prefix = format!("{AGENT_THREAD_ENV}=");
    let value = raw
        .split('\0')
        .find_map(|entry| entry.strip_prefix(&prefix))?;
    let value = js_trim(value);
    (!value.is_empty()).then(|| value.to_owned())
}

/// `AgentListener`: a listener with an agent thread in its environment. An agent CLI has one too,
/// but its own ports are not servers it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentListener {
    pub thread_id: String,
    pub is_agent_cli: bool,
}

/// `parseProcStatParent`: the command field of `/proc/<pid>/stat` can hold spaces.
pub fn parse_proc_stat_parent(raw: &str) -> Option<i64> {
    let after = raw.rfind(')').map_or(raw, |index| &raw[index + 1..]);
    js_trim(after).split(' ').nth(1)?.parse().ok()
}

/// The digits at the start of `text` and what follows them.
fn leading_number(text: &str) -> Option<(i64, &str)> {
    let end = text
        .find(|digit: char| !digit.is_ascii_digit())
        .unwrap_or(text.len());
    Some((text[..end].parse().ok()?, &text[end..]))
}

/// The text after one space, unless it holds what `.` in a JavaScript pattern does not match.
fn rest_of_line(text: &str) -> Option<&str> {
    text.strip_prefix(is_js_space)
        .filter(|rest| !rest.contains(['\r', '\u{2028}', '\u{2029}']))
}

/// `parsePsEnvironmentThreads`: macOS `ps -E -o pid=,ppid=,command=`, which appends each process's
/// launch environment to its arguments. `server_pids` are the parents of agent CLIs.
pub fn parse_ps_environment_threads(
    raw: &str,
    server_pids: &[i64],
) -> HashMap<i64, Option<AgentListener>> {
    raw.split('\n')
        .filter_map(|line| {
            let (pid, rest) = leading_number(line.trim_start_matches(is_js_space))?;
            let parent = rest.trim_start_matches(is_js_space);
            if parent.len() == rest.len() {
                return None;
            }
            let (parent, rest) = leading_number(parent)?;
            let command = rest_of_line(rest)?;
            let listener = agent_thread_assignment(command)
                .filter(|_| !has_devtools_port(command))
                .map(|thread| AgentListener {
                    thread_id: thread.to_owned(),
                    is_agent_cli: server_pids.contains(&parent),
                });
            Some((pid, listener))
        })
        .collect()
}

/// `parsePsCommandLines`.
pub fn parse_ps_command_lines(raw: &str) -> IndexMap<i64, String> {
    raw.split('\n')
        .filter_map(|line| {
            let (pid, rest) = leading_number(line.trim_start_matches(is_js_space))?;
            Some((pid, rest_of_line(rest)?.to_owned()))
        })
        .collect()
}

pub type Variables = IndexMap<String, String>;

/// `parseEnvironmentVariables`. `entries` are `NAME=value`; the first of a name counts.
pub fn parse_environment_variables<'a>(
    entries: impl Iterator<Item = &'a str>,
    names: &[String],
) -> Variables {
    let mut variables = Variables::new();
    for entry in entries {
        let found = names
            .iter()
            .find_map(|name| Some((name, entry.strip_prefix(name.as_str())?.strip_prefix('=')?)));
        if let Some((name, value)) = found {
            variables
                .entry(name.clone())
                .or_insert_with(|| value.to_owned());
        }
    }
    variables
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessTableRow {
    pub pid: i64,
    pub ppid: i64,
    pub pgid: i64,
}

pub type ProcessTable = IndexMap<i64, ProcessTableRow>;

/// `agentCommandsInGroup`: the agent commands that signaling a group stops, by the variable
/// naming each. A job the command moved to its own group inherits the name from its parent, and
/// stopping that job does not end the command.
pub fn agent_commands_in_group(
    variables: &HashMap<i64, Variables>,
    leader: ProcessTableRow,
) -> Variables {
    // An unreadable parent cannot rule out an inherited name.
    let (Some(parent), Some(own)) = (variables.get(&leader.ppid), variables.get(&leader.pid))
    else {
        return Variables::new();
    };
    own.iter()
        .filter(|(name, command)| !command.is_empty() && parent.get(*name) != Some(*command))
        .map(|(name, command)| (name.clone(), command.clone()))
        .collect()
}

/// `parseProcessTable`.
pub fn parse_process_table(raw: &str) -> ProcessTable {
    raw.split('\n')
        .filter_map(|line| {
            let mut fields = line
                .split(is_js_space)
                .filter(|field| !field.is_empty())
                .map(|field| field.parse::<i64>().ok());
            let row = ProcessTableRow {
                pid: fields.next()??,
                ppid: fields.next()??,
                pgid: fields.next()??,
            };
            Some((row.pid, row))
        })
        .collect()
}

/// `stoppableProcessGroup`: the process group that stopping `pid` signals. Shells with job control
/// and agent tool shells give every job its own group, so the group is the job. `None` when the
/// group also holds a server, a direct child of one (agent CLIs and terminal shells), or one of
/// its ancestors. `server_pids` are ortresd, Node and their process launchers.
pub fn stoppable_process_group(table: &ProcessTable, pid: i64, server_pids: &[i64]) -> Option<i64> {
    let group = table.get(&pid)?.pgid;
    if group <= 1 {
        return None;
    }
    let mut guarded: HashSet<i64> = server_pids.iter().copied().collect();
    for server in server_pids {
        let mut parent = table.get(server).map(|row| row.ppid);
        while let Some(pid) = parent.filter(|pid| *pid > 1) {
            // A server's own ancestors are walked in its turn.
            if !guarded.insert(pid) {
                break;
            }
            parent = table.get(&pid).map(|row| row.ppid);
        }
    }
    let holds_guarded = table.values().any(|row| {
        row.pgid == group && (guarded.contains(&row.pid) || server_pids.contains(&row.ppid))
    });
    (!holds_guarded).then_some(group)
}
