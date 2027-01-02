//! `prepareRecentThreads`: the sessions of one project that an import may take.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};

use ortres_shared::js_text::locale_compare;
use ortres_store::provider_session_runtime::AgentSessionImportSource;

use super::super::agent_session_importer::inputs::{AgentSessionRecentThread, SessionWorktree};
use super::discover::{Candidate, Transcript};
use super::files::{DirectoryProjects, Identity, directory_identity, resolve_absolute, stat};
use super::parse::{
    Parsed, TranscriptMetadata, codex_history_base, codex_rollout_ids, parse_codex_thread_names,
    parse_records,
};
use super::records::{Prefix, Record, Snapshot, Source, is_compressed, read_transcript};
use super::{MAX_IMPORTED_TRANSCRIPT_BYTES, Services, lock};
use crate::workspace_paths::{path_basename, path_join};

const RECENT_THREAD_WINDOW_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const MAX_IMPORT_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_IMPORT_TRANSCRIPTS: usize = 100;
const MAX_CODEX_SESSION_INDEX_BYTES: u64 = 1024 * 1024;

pub struct Import<'a> {
    services: &'a Services,
    candidates: &'a [Candidate],
    root_identity: String,
    projects: DirectoryProjects,
    worktrees: HashMap<String, Option<SessionWorktree>>,
    /// The sessions already told of, by instance.
    sessions: HashSet<(String, String)>,
    bytes_remaining: u64,
    transcripts_remaining: usize,
    /// Each instance's rollouts, by rollout ID.
    rollout_paths: HashMap<String, HashMap<String, String>>,
    thread_names: HashMap<String, HashMap<String, String>>,
}

/// `readCodexThreadNames`.
fn read_codex_thread_names(home: &str) -> std::io::Result<HashMap<String, String>> {
    let mut file = File::open(path_join(home, "session_index.jsonl"))?;
    let start = file
        .metadata()?
        .len()
        .saturating_sub(MAX_CODEX_SESSION_INDEX_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(MAX_CODEX_SESSION_INDEX_BYTES)
        .read_to_end(&mut bytes)?;
    let contents = String::from_utf8_lossy(&bytes);
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(&contents);
    // A tail read can start mid-record.
    let whole = contents.split_once('\n').filter(|_| start > 0);
    Ok(parse_codex_thread_names(
        whole.map_or(contents, |(_, whole)| whole),
    ))
}

impl<'a> Import<'a> {
    pub fn new(services: &'a Services, candidates: &'a [Candidate], root: &str) -> Self {
        let folders = &services.folders;
        // The scan counts a linked worktree's sessions toward its main checkout, so they are
        // imported with it.
        let directories = candidates
            .iter()
            .filter_map(|candidate| resolve_absolute(&candidate.cwd, &folders.home));
        Self {
            root_identity: directory_identity(root, None),
            projects: folders.resolve_directory_projects(directories),
            services,
            candidates,
            worktrees: HashMap::new(),
            sessions: HashSet::new(),
            bytes_remaining: MAX_IMPORT_BYTES,
            transcripts_remaining: MAX_IMPORT_TRANSCRIPTS,
            rollout_paths: HashMap::new(),
            thread_names: HashMap::new(),
        }
    }

    fn belongs_to_root(&mut self, resolved: &str) -> bool {
        if directory_identity(resolved, None) == self.root_identity {
            return true;
        }
        if !self.projects.contains_key(resolved) {
            let folders = &self.services.folders;
            let found = folders.resolve_directory_projects([resolved.to_owned()]);
            self.projects.extend(found);
        }
        let project = self.projects.get(resolved).and_then(Option::as_ref);
        project.is_some_and(|project| project.key == self.root_identity)
    }

    /// The root's linked worktree that the directory is, if it is one.
    fn root_worktree(&mut self, resolved: &str) -> Option<SessionWorktree> {
        if let Some(known) = self.worktrees.get(resolved) {
            return known.clone();
        }
        let project = self.projects.get(resolved).and_then(Option::as_ref);
        let git_dir = project
            .filter(|_| directory_identity(resolved, None) != self.root_identity)
            .and_then(|project| project.worktree_git_dir.as_deref());
        let worktree = git_dir.map(|git_dir| SessionWorktree {
            path: resolved.to_owned(),
            branch: self.services.folders.worktree_branch(git_dir),
        });
        self.worktrees.insert(resolved.to_owned(), worktree.clone());
        worktree
    }

    /// The project's transcripts of the last days, newest first.
    fn eligible(&mut self) -> Vec<(&'a Candidate, &'a Transcript)> {
        let now = self.services.folders.now();
        let window = now - RECENT_THREAD_WINDOW_MS..=now;
        let mut eligible = Vec::new();
        for candidate in self.candidates {
            let resolved = resolve_absolute(&candidate.cwd, &self.services.folders.home);
            if !resolved.is_some_and(|resolved| self.belongs_to_root(&resolved)) {
                continue;
            }
            let transcripts = candidate.transcripts.iter();
            let recent = transcripts.filter(|read| window.contains(&read.identity.mtime_ms));
            eligible.extend(recent.map(|transcript| (candidate, transcript)));
        }
        eligible.sort_by(|(_, left), (_, right)| {
            let (left, right) = (&left.identity, &right.identity);
            let by_time = right.mtime_ms.cmp(&left.mtime_ms);
            by_time.then_with(|| locale_compare(&left.file_path, &right.file_path))
        });
        eligible
    }

    fn rollout_path(&mut self, instance_id: &str, rollout_id: &str) -> Option<String> {
        let candidates = self.candidates;
        let paths = self
            .rollout_paths
            .entry(instance_id.to_owned())
            .or_insert_with(|| {
                candidates
                    .iter()
                    .filter(|candidate| {
                        candidate.source == Source::Codex
                            && candidate.home.provider_instance_id == instance_id
                    })
                    .flat_map(|candidate| &candidate.transcripts)
                    .filter_map(|transcript| {
                        let path = &transcript.identity.file_path;
                        let (thread, rollout) = codex_rollout_ids(path)?;
                        Some((rollout.unwrap_or(thread).to_owned(), path.clone()))
                    })
                    .collect()
            });
        paths.get(rollout_id).cloned()
    }

    /// `readCodexHistoryBase`: the prefixes a rewound rollout inherits, oldest first. Without all of
    /// them the rollout is imported on its own.
    fn inherited_records(&mut self, instance_id: &str, snapshot: &Snapshot) -> Option<Vec<Record>> {
        let mut prefixes: Vec<Vec<Record>> = Vec::new();
        let mut visited = HashSet::new();
        let mut history_bytes = snapshot.history_bytes;
        let mut base = codex_history_base(&snapshot.records);
        while let Some((rollout_id, end_byte_offset)) = base {
            if visited.contains(&rollout_id) {
                return None;
            }
            let file_path = self.rollout_path(instance_id, &rollout_id)?;
            if end_byte_offset > self.bytes_remaining {
                return None;
            }
            visited.insert(rollout_id);
            let stats = stat(&file_path).filter(|stats| stats.is_file)?;
            self.bytes_remaining -= end_byte_offset;
            let prefix = Prefix {
                end_byte_offset,
                history_bytes,
            };
            let identity = Identity::of(&file_path, &stats);
            let mut inherited = read_transcript(&identity, Source::Codex, Some(prefix))?;
            history_bytes = inherited.history_bytes;
            base = codex_history_base(&inherited.records);
            // The rollout's own session_meta names the thread; inherited ones may name a fork
            // parent.
            inherited
                .records
                .retain(|record| !record.is("session_meta"));
            prefixes.push(inherited.records);
        }
        Some(prefixes.into_iter().rev().flatten().collect())
    }

    fn saved_title(&mut self, home: &str, session_id: &str) -> Option<String> {
        let names = self
            .thread_names
            .entry(home.to_owned())
            .or_insert_with(|| read_codex_thread_names(home).unwrap_or_default());
        names.get(session_id).cloned()
    }

    /// `None` for a transcript that is not worth telling of.
    fn read(
        &mut self,
        candidate: &Candidate,
        transcript: &Transcript,
        completed: Option<&Vec<&AgentSessionImportSource>>,
    ) -> Option<AgentSessionRecentThread> {
        const SKIPPED: Option<AgentSessionRecentThread> = Some(AgentSessionRecentThread::Skipped);
        let is_spent = self.transcripts_remaining == 0 || self.bytes_remaining == 0;
        if completed.is_none() && is_spent {
            return SKIPPED;
        }
        let file_path = &transcript.identity.file_path;
        let Some(stats) = stat(file_path).filter(|stats| stats.is_file) else {
            return SKIPPED;
        };
        let identity = Identity::of(file_path, &stats);
        let source = candidate.source;
        let instance_id = &candidate.home.provider_instance_id;
        let recorded = completed.into_iter().flatten().find(|recorded| {
            recorded.provider == source.as_str() && identity.is_recorded_in(recorded)
        });
        if let Some(recorded) = recorded {
            let session = (instance_id.clone(), recorded.provider_session_id.clone());
            return self.sessions.insert(session).then(|| {
                AgentSessionRecentThread::AlreadyImported {
                    source: (*recorded).clone(),
                }
            });
        }
        if self.transcripts_remaining == 0
            || identity.size > MAX_IMPORTED_TRANSCRIPT_BYTES
            || identity.size > self.bytes_remaining
        {
            return SKIPPED;
        }
        self.transcripts_remaining -= 1;
        self.bytes_remaining -= identity.size;
        let Some(snapshot) = read_transcript(&identity, source, None) else {
            return SKIPPED;
        };
        let folders = &self.services.folders;
        let cwd = snapshot.cwd.clone();
        let cwd = cwd.map(|cwd| folders.project_cwd(cwd, &transcript.project_roots));
        let cwd = cwd.and_then(|cwd| resolve_absolute(&cwd, &folders.home));
        let Some(cwd) = cwd.filter(|cwd| self.belongs_to_root(cwd)) else {
            return SKIPPED;
        };
        let worktree = self.root_worktree(&cwd);
        let inherited = match source {
            Source::Codex => self.inherited_records(instance_id, &snapshot),
            Source::Claude | Source::Pi | Source::OpenCode => None,
        };
        let has_whole_history = source != Source::Codex || inherited.is_some();
        let mut records = inherited.unwrap_or_default();
        records.extend(snapshot.records);
        let suffix = if is_compressed(file_path) {
            ".jsonl.zst"
        } else {
            ".jsonl"
        };
        let name = path_basename(file_path);
        let input = TranscriptMetadata {
            source,
            provider_instance_id: instance_id.clone(),
            fallback_session_id: name.strip_suffix(suffix).unwrap_or(name).to_owned(),
            last_active_at_ms: transcript.identity.mtime_ms,
        };
        let dropped = snapshot.dropped_message_count;
        let mut thread = match parse_records(input, &records, snapshot.claude_fields, dropped) {
            Parsed::Thread(thread) => thread,
            Parsed::Empty if has_whole_history => {
                // Never recorded as imported, so charging it would starve real sessions every run.
                self.transcripts_remaining += 1;
                return None;
            }
            // An unreadable history base may hold the conversation.
            Parsed::Empty | Parsed::Rejected => return SKIPPED,
        };
        if source == Source::Codex
            && let Some(title) = self.saved_title(&candidate.home.path, &thread.provider_session_id)
        {
            thread.title = title;
        }
        let session_id = thread.provider_session_id.clone();
        let source = identity.source(source.as_str(), instance_id, &session_id);
        Some(if self.sessions.insert((instance_id.clone(), session_id)) {
            AgentSessionRecentThread::Importable {
                thread,
                source,
                worktree,
            }
        } else {
            AgentSessionRecentThread::Duplicate { source }
        })
    }

    /// Tells of each transcript until `tell` returns false.
    pub fn run(
        &mut self,
        completed_sources: &[AgentSessionImportSource],
        mut tell: impl FnMut(AgentSessionRecentThread) -> bool,
    ) {
        let mut completed: HashMap<(&str, &str), Vec<&AgentSessionImportSource>> = HashMap::new();
        for source in completed_sources {
            let key = (&*source.provider_instance_id, &*source.file_path);
            completed.entry(key).or_default().push(source);
        }
        for (candidate, transcript) in self.eligible() {
            let instance_id = &*candidate.home.provider_instance_id;
            let own = completed.get(&(instance_id, &*transcript.identity.file_path));
            let outcome = {
                let _reading = lock(&self.services.import_read_lock);
                self.read(candidate, transcript, own)
            };
            if outcome.is_some_and(|outcome| !tell(outcome)) {
                return;
            }
        }
    }
}
