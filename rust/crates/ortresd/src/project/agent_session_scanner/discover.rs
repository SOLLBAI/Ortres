//! `collectCandidates`: the sessions that the agents left on this host, by the folder each ran in.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;

use ortres_paths::expand_home_path;
use ortres_provider::server_usage::{pi_home, resolve_pi_sessions_dir};
use ortres_shared::host_process;
use ortres_shared::js_text::{js_trim, locale_compare};
use ortres_store::provider_session_runtime::{AgentSessionImportSource, ProviderSessionRuntime};
use serde_json::Value;

use super::super::agent_session_importer::recent_threads::decode_imported_transcript_payload;
use super::files::{Folders, Identity, directory_identity, list_directory, stat};
use super::parse::codex_rollout_ids;
use super::records::{Cwd, MetadataBudget, Source, is_compressed, read_cwd};
use crate::provider::drivers::codex_home_layout::{CodexSettings, resolve_codex_home_layout};
use crate::usage_instances::{
    CLAUDE_FIELDS, CODEX_FIELDS, Host, HostEnvironment, decode, is_array_index, is_enabled,
    merged_environment, text,
};
use crate::workspace_paths::{path_join, path_resolve};

/// Codex records a chat's project only here; moving a chat leaves its rollout cwd unchanged.
const CODEX_STATE_DATABASE: &str = "state_5.sqlite";
const MAX_CODEX_PROJECT_ROOT_ROWS: i64 = 100_000;
const MAX_TRANSCRIPTS_PER_SOURCE: usize = 5000;
const MAX_DISCOVERY_OPERATIONS_PER_SOURCE: usize = MAX_TRANSCRIPTS_PER_SOURCE * 4;
const MAX_METADATA_BYTES_PER_SOURCE: u64 = 64 * 1024 * 1024;
const MAX_METADATA_OPERATIONS_PER_SOURCE: usize = MAX_TRANSCRIPTS_PER_SOURCE * 4;
const MAX_METADATA_RECORDS_PER_SOURCE: usize = 100_000;

/// Where an instance keeps its sessions.
#[derive(Debug, PartialEq, Eq)]
pub struct Home {
    pub path: String,
    pub provider_instance_id: String,
}

#[derive(Debug, Clone)]
pub struct Transcript {
    pub identity: Identity,
    pub home: Arc<Home>,
    pub project_roots: Vec<String>,
}

/// `RawCandidate`: one instance's sessions in one folder.
#[derive(Debug)]
pub struct Candidate {
    pub cwd: String,
    pub source: Source,
    pub home: Arc<Home>,
    pub last_active_at_ms: i64,
    pub transcripts: Vec<Transcript>,
}

pub struct Collected {
    pub candidates: Vec<Candidate>,
    pub truncated: bool,
    pub metadata_truncated: bool,
}

/// An instance's variable. `Err` is a value that only Node can read.
fn configured_variable<'a>(instance: &'a Value, name: &str) -> Result<Option<&'a str>, ()> {
    let variables = instance.get("environment").and_then(Value::as_array);
    let mut variables = variables.into_iter().flatten().rev();
    let Some(variable) = variables.find(|variable| variable["name"] == name) else {
        return Ok(None);
    };
    if variable["sensitive"] == true || variable["valueRedacted"] == true {
        return Err(());
    }
    Ok(variable["value"].as_str())
}

/// An instance's variable, else the host's.
fn variable<'a>(instance: &'a Value, host: &Host<'a>, name: &str) -> Result<Option<&'a str>, ()> {
    let is_named = |key: &str| {
        if host.windows {
            key.eq_ignore_ascii_case(name)
        } else {
            key == name
        }
    };
    let inherited = host.environment.iter().find(|(key, _)| is_named(key));
    let inherited = inherited.map(|(_, value)| value.as_str());
    Ok(configured_variable(instance, name)?.or(inherited))
}

/// The home as an instance's settings and environment name it. The inner `None` is an instance whose
/// config does not decode; `Err` is one that only Node can read.
fn home_of(source: Source, instance: &Value, host: &Host<'_>) -> Result<Option<String>, ()> {
    let absolute = |path: &str| path_resolve(&[&expand_home_path(js_trim(path), host.home)]);
    let config = instance.get("config").filter(|config| !config.is_null());
    match source {
        Source::Pi => {
            const READ: [&str; 4] = [
                "PI_CODING_AGENT_DIR",
                "PI_CODING_AGENT_SESSION_DIR",
                "HOME",
                "USERPROFILE",
            ];
            let is_read = |variable: &&Value| {
                let name = variable["name"].as_str().unwrap_or_default();
                let mut read = READ.iter();
                read.any(|read| *read == name || (host.windows && read.eq_ignore_ascii_case(name)))
            };
            let variables = instance.get("environment").and_then(Value::as_array);
            let variables: Vec<Value> = variables
                .into_iter()
                .flatten()
                .filter(is_read)
                .cloned()
                .collect();
            let environment = merged_environment(Some(&variables), host).ok_or(())?;
            let home = pi_home(&environment, host.home, host_process::platform());
            let cwd = path_resolve(&["."]);
            let sessions =
                resolve_pi_sessions_dir(&environment, &home, Path::new(&cwd), &[".pi", "agent"]);
            Ok(Some(path_resolve(&[&sessions.to_string_lossy()])))
        }
        Source::Claude => {
            let Some(config) = decode(config, CLAUDE_FIELDS)? else {
                return Ok(None);
            };
            let configured = text(&config, "homePath");
            if !configured.is_empty() {
                return Ok(Some(absolute(&configured)));
            }
            let named = variable(instance, host, "CLAUDE_CONFIG_DIR")?.map(js_trim);
            Ok(Some(match named.filter(|named| !named.is_empty()) {
                Some(named) => absolute(named),
                None => path_join(host.home, ".claude"),
            }))
        }
        Source::Codex => {
            let Some(config) = decode(config, CODEX_FIELDS)? else {
                return Ok(None);
            };
            let mut settings = CodexSettings {
                home_path: text(&config, "homePath"),
                shadow_home_path: text(&config, "shadowHomePath"),
            };
            let named = variable(instance, host, "CODEX_HOME")?;
            if settings.home_path.is_empty()
                && settings.shadow_home_path.is_empty()
                && let Some(named) = named.filter(|named| !js_trim(named).is_empty())
            {
                named.clone_into(&mut settings.home_path);
            }
            let layout = resolve_codex_home_layout(&settings, host.home);
            Ok(Some(path_resolve(&[&layout.shared_home_path])))
        }
        Source::OpenCode => {
            let named = variable(instance, host, "OPENCODE_DATA_DIR")?.map(js_trim);
            if let Some(first) = named
                .filter(|named| !named.is_empty())
                .and_then(|named| named.split(',').next())
                .map(js_trim)
                .filter(|first| !first.is_empty())
            {
                return Ok(Some(absolute(first)));
            }
            let data_home = variable(instance, host, "XDG_DATA_HOME")?.map(js_trim);
            let base = match data_home.filter(|value| !value.is_empty()) {
                Some(value) => absolute(value),
                None => path_join(host.home, ".local/share"),
            };
            Ok(Some(path_resolve(&[&path_join(&base, "opencode")])))
        }
    }
}

/// The homes of the enabled instances, each source's default instance first. `None` when only Node
/// can read where one of them is.
pub fn instance_homes(settings: &Value, home: &str) -> Option<Vec<(Source, Home)>> {
    let environment: HostEnvironment = host_process::environment()
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
        .collect();
    let host = Host {
        environment: &environment,
        home,
        secrets_dir: Path::new(""),
        windows: cfg!(windows),
    };
    let empty = serde_json::Map::new();
    let instances = match settings.get("providerInstances") {
        None => &empty,
        Some(instances) => instances.as_object()?,
    };
    let is_alone = ortres_fs::collation::alone();
    if !is_alone && instances.keys().any(|id| is_array_index(id)) {
        return None;
    }
    let mut homes = Vec::new();
    for source in Source::ALL {
        let driver = source.as_str();
        // An instance that is not configured is not enabled either.
        let mut enabled = Vec::new();
        for (id, instance) in instances {
            if instance["driver"] == driver && is_enabled(instance.as_object()?, driver)? {
                enabled.push((id, instance));
            }
        }
        enabled.sort_by_key(|(id, _)| *id != driver);
        for (id, instance) in enabled {
            let path = match home_of(source, instance, &host) {
                Ok(path) => path,
                // Only the sessions of this instance are not found then.
                Err(()) if is_alone => continue,
                Err(()) => return None,
            };
            if let Some(path) = path {
                let provider_instance_id = id.clone();
                homes.push((
                    source,
                    Home {
                        path,
                        provider_instance_id,
                    },
                ));
            }
        }
    }
    Some(homes)
}

/// A walk through one home, which stops once its operations are spent.
struct Walk {
    home: Arc<Home>,
    remaining: usize,
    truncated: bool,
    transcripts: Vec<Transcript>,
}

impl Walk {
    /// Whether an operation is left; without one the walk is cut short.
    fn may_go_on(&mut self) -> bool {
        self.truncated |= self.remaining == 0;
        self.remaining > 0
    }

    fn read_directory(&mut self, directory: &str) -> Vec<String> {
        if !self.may_go_on() {
            return Vec::new();
        }
        self.remaining -= 1;
        list_directory(directory)
    }

    /// The entries as `toSorted().toReversed()` puts them.
    fn read_newest_first(&mut self, directory: &str) -> Vec<String> {
        let mut entries = self.read_directory(directory);
        entries.sort_by(|left, right| right.encode_utf16().cmp(left.encode_utf16()));
        entries
    }

    /// Whether the walk may go on.
    fn add(&mut self, file_path: &str) -> bool {
        if !self.may_go_on() {
            return false;
        }
        self.remaining -= 1;
        if let Some(stats) = stat(file_path).filter(|stats| stats.is_file) {
            self.transcripts.push(Transcript {
                identity: Identity::of(file_path, &stats),
                home: Arc::clone(&self.home),
                project_roots: Vec::new(),
            });
        }
        true
    }

    fn claude(&mut self) {
        let projects = path_join(&self.home.path, "projects");
        // Folder names carry no date, so the newest folders are read first: a budget that runs out
        // then drops the oldest sessions. Dating has its own allowance, apart from the reads.
        let dates = self.remaining;
        let names = self.read_directory(&projects);
        let (to_date, undated) = names.split_at(dates.min(names.len()));
        let mut dated: Vec<_> = to_date
            .iter()
            .filter_map(|name| {
                let stats = stat(&path_join(&projects, name))?;
                stats.is_directory.then_some((name, stats.mtime_ms))
            })
            .collect();
        dated.sort_by(|(left, left_ms), (right, right_ms)| {
            right_ms
                .cmp(left_ms)
                .then_with(|| locale_compare(left, right))
        });
        for name in dated.into_iter().map(|(name, _)| name).chain(undated) {
            if !self.may_go_on() {
                return;
            }
            let directory = path_join(&projects, name);
            for entry in self.read_directory(&directory) {
                if entry.ends_with(".jsonl") && !self.add(&path_join(&directory, &entry)) {
                    return;
                }
            }
        }
    }

    fn codex(&mut self) {
        self.codex_folder(&path_join(&self.home.path, "sessions"), 3);
        let project_roots = codex_project_roots(&self.home.path).unwrap_or_default();
        for transcript in &mut self.transcripts {
            let ids = codex_rollout_ids(&transcript.identity.file_path);
            if let Some(roots) = ids.and_then(|(thread, _)| project_roots.get(thread)) {
                transcript.project_roots.clone_from(roots);
            }
        }
    }

    /// The folders of the years, the months and the days, then the rollouts of a day.
    fn codex_folder(&mut self, directory: &str, levels: usize) {
        for entry in self.read_newest_first(directory) {
            let path = path_join(directory, &entry);
            if levels > 0 {
                if !self.may_go_on() {
                    return;
                }
                self.codex_folder(&path, levels - 1);
            } else if entry.starts_with("rollout-")
                && (entry.ends_with(".jsonl") || is_compressed(&entry))
                && !self.add(&path)
            {
                return;
            }
        }
    }

    /// Pi nests sessions in one directory per cwd, but a custom session directory holds them flat.
    fn pi(&mut self) {
        let sessions = self.home.path.clone();
        for entry in self.read_directory(&sessions) {
            if !self.may_go_on() {
                return;
            }
            let path = path_join(&sessions, &entry);
            if entry.ends_with(".jsonl") {
                self.add(&path);
                continue;
            }
            for nested in self.read_directory(&path) {
                if nested.ends_with(".jsonl") && !self.add(&path_join(&path, &nested)) {
                    break;
                }
            }
        }
    }

    /// OpenCode keeps one JSON session under storage/session/<project>/<session>.json, whose
    /// messages and text parts sit beside it keyed by session and message IDs.
    fn opencode(&mut self) {
        let sessions = path_join(&self.home.path, "storage/session");
        for project in self.read_directory(&sessions) {
            if !self.may_go_on() {
                return;
            }
            let directory = path_join(&sessions, &project);
            for entry in self.read_newest_first(&directory) {
                if entry.ends_with(".json") && !self.add(&path_join(&directory, &entry)) {
                    return;
                }
            }
        }
    }
}

/// `readCodexProjectRoots`: the folders of each chat's project.
fn codex_project_roots(home: &str) -> rusqlite::Result<HashMap<String, Vec<String>>> {
    use rusqlite::OpenFlags;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let database = path_join(home, CODEX_STATE_DATABASE);
    let connection = rusqlite::Connection::open_with_flags(database, flags)?;
    connection.busy_timeout(std::time::Duration::from_millis(100))?;
    let mut statement = connection.prepare(
        "SELECT threads.id AS id, project_roots.path AS path
         FROM threads JOIN project_roots ON project_roots.project_id = threads.project_id
         ORDER BY threads.rowid DESC, project_roots.position LIMIT ?",
    )?;
    let mut rows = statement.query([MAX_CODEX_PROJECT_ROOT_ROWS])?;
    let mut roots: HashMap<String, Vec<String>> = HashMap::new();
    while let Some(row) = rows.next()? {
        let (id, root) = (row.get_ref(0)?, row.get_ref(1)?);
        let (Ok(id), Ok(root)) = (id.as_str(), root.as_str()) else {
            continue;
        };
        if !js_trim(root).is_empty() {
            roots
                .entry(id.to_owned())
                .or_default()
                .push(root.to_owned());
        }
    }
    Ok(roots)
}

struct Discovered {
    transcripts: Vec<Transcript>,
    truncated: bool,
    used: usize,
}

fn discover(source: Source, home: &Arc<Home>, budget: usize) -> Discovered {
    let mut walk = Walk {
        home: Arc::clone(home),
        remaining: budget,
        truncated: false,
        transcripts: Vec::new(),
    };
    if budget == 0 {
        walk.truncated = true;
    } else {
        match source {
            Source::Claude => walk.claude(),
            Source::Codex => walk.codex(),
            Source::Pi => walk.pi(),
            Source::OpenCode => walk.opencode(),
        }
    }
    Discovered {
        used: budget - walk.remaining,
        transcripts: walk.transcripts,
        truncated: walk.truncated,
    }
}

/// Splits the operations between the homes. What small homes left unused goes to the homes that ran
/// out, which are scanned again with it; every repeat has fewer of those.
fn discover_all(source: Source, homes: &[Arc<Home>]) -> Vec<Discovered> {
    let total = MAX_DISCOVERY_OPERATIONS_PER_SOURCE;
    let mut discovered: Vec<_> = homes
        .iter()
        .enumerate()
        .map(|(index, home)| {
            let share = total / homes.len() + usize::from(index < total % homes.len());
            discover(source, home, share)
        })
        .collect();
    let used: usize = discovered.iter().map(|result| result.used).sum();
    let mut unused = total.saturating_sub(used);
    loop {
        let count = discovered.iter().filter(|result| result.truncated).count();
        if unused == 0 || count == 0 {
            return discovered;
        }
        let starved = discovered.iter_mut().zip(homes);
        let starved = starved.filter(|(result, _)| result.truncated);
        for (position, (result, home)) in starved.enumerate() {
            if unused == 0 {
                break;
            }
            let before = result.used;
            *result = discover(source, home, before + unused.div_ceil(count - position));
            unused = unused.saturating_sub(result.used.saturating_sub(before));
        }
    }
}

/// `selectMetadataTranscripts`: the instances take turns.
fn select_transcripts(transcripts: Vec<Transcript>) -> Vec<Transcript> {
    let mut by_instance: Vec<(Arc<Home>, VecDeque<Transcript>)> = Vec::new();
    for transcript in transcripts {
        let known = by_instance
            .iter_mut()
            .find(|(home, _)| Arc::ptr_eq(home, &transcript.home));
        match known {
            Some((_, own)) => own.push_back(transcript),
            None => by_instance.push((Arc::clone(&transcript.home), VecDeque::from([transcript]))),
        }
    }
    let mut selected = Vec::new();
    while selected.len() < MAX_TRANSCRIPTS_PER_SOURCE && !by_instance.is_empty() {
        let left = MAX_TRANSCRIPTS_PER_SOURCE - selected.len();
        let round = by_instance
            .iter_mut()
            .filter_map(|(_, own)| own.pop_front());
        selected.extend(round.take(left));
        by_instance.retain(|(_, own)| !own.is_empty());
    }
    selected
}

/// The transcripts that were imported, and the cwd each was imported with, by instance and file.
type Imported = HashMap<(String, String), Vec<(String, AgentSessionImportSource)>>;

fn imported_transcripts(runtimes: &[ProviderSessionRuntime]) -> Imported {
    let mut imported = Imported::new();
    for payload in runtimes
        .iter()
        .filter_map(|runtime| runtime.runtime_payload.as_ref())
    {
        let Some(sources) = decode_imported_transcript_payload(payload) else {
            continue;
        };
        let Some(cwd) = payload["cwd"].as_str() else {
            continue;
        };
        for source in sources {
            let key = (
                source.provider_instance_id.clone(),
                source.file_path.clone(),
            );
            imported
                .entry(key)
                .or_default()
                .push((cwd.to_owned(), source));
        }
    }
    imported
}

/// `groupTranscriptsByCwd`.
fn group_by_cwd(
    source: Source,
    transcripts: Vec<Transcript>,
    budget: &mut MetadataBudget,
    imported: &Imported,
    folders: &Folders,
    candidates: &mut Vec<Candidate>,
) {
    let mut known: HashMap<(String, String), usize> = HashMap::new();
    for transcript in transcripts {
        let (identity, home) = (&transcript.identity, &transcript.home);
        let key = (
            home.provider_instance_id.clone(),
            identity.file_path.clone(),
        );
        // Unchanged imported transcripts keep their import cwd, so they never spend the read
        // budget. Codex is excluded: its first record carries the cwd and the subagent marker, and
        // rollouts imported before subagents were skipped must still be excluded by it.
        let earlier = imported.get(&key).filter(|_| source != Source::Codex);
        let earlier = earlier.into_iter().flatten().find(|(_, imported)| {
            imported.provider == source.as_str() && identity.is_recorded_in(imported)
        });
        let cwd = match earlier {
            Some((cwd, _)) => cwd.clone(),
            None => match read_cwd(source, identity, budget) {
                Cwd::At(cwd) => cwd,
                Cwd::Unknown | Cwd::Excluded => continue,
            },
        };
        let cwd = folders.project_cwd(cwd, &transcript.project_roots);
        let next = candidates.len();
        let at = *known.entry((key.0, cwd.clone())).or_insert(next);
        if at == next {
            candidates.push(Candidate {
                cwd,
                source,
                home: Arc::clone(home),
                last_active_at_ms: identity.mtime_ms,
                transcripts: Vec::new(),
            });
        }
        if let Some(candidate) = candidates.get_mut(at) {
            candidate.last_active_at_ms = candidate.last_active_at_ms.max(identity.mtime_ms);
            candidate.transcripts.push(transcript);
        }
    }
}

/// `collectCandidates`.
pub fn collect(
    homes: Vec<(Source, Home)>,
    runtimes: &[ProviderSessionRuntime],
    folders: &Folders,
) -> Collected {
    let imported = imported_transcripts(runtimes);
    let mut seen = HashSet::new();
    let homes: Vec<_> = homes
        .into_iter()
        .filter(|(source, home)| {
            seen.insert((source.as_str(), directory_identity(&home.path, None)))
        })
        .map(|(source, home)| (source, Arc::new(home)))
        .collect();
    let mut collected = Collected {
        candidates: Vec::new(),
        truncated: false,
        metadata_truncated: false,
    };
    for source in Source::ALL {
        let own = homes.iter().filter(|(of, _)| *of == source);
        let own: Vec<_> = own.map(|(_, home)| Arc::clone(home)).collect();
        let mut transcripts = Vec::new();
        for result in discover_all(source, &own) {
            collected.truncated |= result.truncated;
            transcripts.extend(result.transcripts);
        }
        transcripts.sort_by(|left, right| {
            let (left, right) = (&left.identity, &right.identity);
            Reverse(left.mtime_ms)
                .cmp(&Reverse(right.mtime_ms))
                .then_with(|| locale_compare(&left.file_path, &right.file_path))
        });
        collected.truncated |= transcripts.len() > MAX_TRANSCRIPTS_PER_SOURCE;
        let mut budget = MetadataBudget {
            bytes: MAX_METADATA_BYTES_PER_SOURCE,
            operations: MAX_METADATA_OPERATIONS_PER_SOURCE,
            records: MAX_METADATA_RECORDS_PER_SOURCE,
            truncated: false,
        };
        group_by_cwd(
            source,
            select_transcripts(transcripts),
            &mut budget,
            &imported,
            folders,
            &mut collected.candidates,
        );
        collected.metadata_truncated |= budget.truncated;
    }
    collected.truncated |= collected.metadata_truncated;
    collected
}
