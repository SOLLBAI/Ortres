//! `make`: the runtime over one folder of definition files.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures::StreamExt;
use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream};
use ortres_shared::js_text::locale_compare;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{OwnedMutexGuard, watch};
use tokio::task::AbortHandle;

use super::super::workflow::ask_kinds::engine_tag;
use super::super::workflows::{
    Delivery, ListFilter, OFF, Reply, RunPredicate, SignalAddress, SignalOptions, SignalOutcome,
    StartOptions, StartResult, StoredValue, UnfinishedRun, WorkflowsService, disabled,
};
use super::files::WorkflowFiles;
use super::problems::{
    OrderedMap, Problem, definition_problems, is_code_file, is_definition_file, load_problem,
};
use super::{
    Definition, Engine, NAMING, RunningEngine, WorkflowDefinitionChangeResult,
    WorkflowDefinitionFile, WorkflowDefinitionFiles, WorkflowDefinitionProblem,
    WorkflowDefinitions, WorkflowDefinitionsLoader,
};
use crate::pull_request::pull_request_service::pull_request_merge_event::Sleep;

// An editor saves in several writes, and a save from here is followed by its own file event.
const RELOAD_SETTLE: Duration = Duration::from_millis(300);
// How often a change held back by unfinished runs is tried again, so it goes in once they end.
const HELD_RETRY: Duration = Duration::from_secs(15);
// A folder that could not be listed is looked at again, since no file event may follow.
const LIST_RETRY: Duration = Duration::from_secs(30);

/// Counts loads across runtimes: one started again would otherwise get back the modules of the
/// last.
static LOADS: AtomicU64 = AtomicU64::new(0);

/// Whether there are runs to read.
pub type Kept = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

/// What `make` takes and reads from its context.
pub struct RuntimeOptions<D> {
    /// The folder of definition files, or one file.
    pub target: PathBuf,
    pub files: Arc<dyn WorkflowFiles>,
    pub loader: Arc<dyn WorkflowDefinitionsLoader<D>>,
    pub engine: Arc<dyn Engine<D>>,
    pub kept: Kept,
    pub sleep: Sleep,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
struct Revision {
    revision: u64,
    problem: Option<String>,
}

/// What only the holder of the lock touches.
struct Folder<D> {
    engine: Option<Arc<dyn RunningEngine>>,
    running: Vec<D>,
    imported: bool,
    unstarted: bool,
    /// Each file as it was last looked at, so one that did not change is not loaded again.
    seen: HashMap<String, String>,
    /// Files that loaded or went away since, kept apart until the change as a whole is taken.
    pending: OrderedMap<Option<Vec<D>>>,
}

/// What `read` shows while a reload is under way, too.
struct Shown<D> {
    /// The last version of each file that loaded, which runs while a newer one does not.
    good: OrderedMap<Vec<D>>,
    broken: OrderedMap<WorkflowDefinitionProblem>,
    /// Files whose change clashes with another file or drops what a run needs, and why.
    held: OrderedMap<Vec<WorkflowDefinitionProblem>>,
    between: Vec<WorkflowDefinitionProblem>,
    /// Code files in the folder that are not loaded because of their name.
    misnamed: Vec<WorkflowDefinitionProblem>,
}

struct Inner<D> {
    options: RuntimeOptions<D>,
    directory: PathBuf,
    single: bool,
    /// One reload at a time.
    folder: Arc<tokio::sync::Mutex<Folder<D>>>,
    shown: Mutex<Shown<D>>,
    /// `None` while an engine is being replaced; callers wait for the one that comes out of it.
    ready: watch::Sender<Option<Arc<dyn WorkflowsService>>>,
    state: watch::Sender<Revision>,
    retrying: AtomicBool,
    closed: AtomicBool,
    tasks: Mutex<Vec<AbortHandle>>,
    /// Files that could not be read when last listed, and the directory if it could not be at start.
    unread: Mutex<HashSet<String>>,
}

impl<D> Drop for Inner<D> {
    fn drop(&mut self) {
        for task in lock(&self.tasks).drain(..) {
            task.abort();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Once `ready` is replaced it must be settled, or every caller waits on it for good.
struct Settle<'a>(&'a watch::Sender<Option<Arc<dyn WorkflowsService>>>);

impl Drop for Settle<'_> {
    fn drop(&mut self) {
        self.0.send_if_modified(|ready| {
            let unsettled = ready.is_none();
            if unsettled {
                *ready = Some(Arc::new(disabled()));
            }
            unsettled
        });
    }
}

fn basename(path: &Path) -> String {
    (path.file_name()).map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

fn told(problem: &WorkflowDefinitionProblem) -> String {
    match &problem.file {
        None => problem.message.clone(),
        Some(file) => format!("{file}: {}", problem.message),
    }
}

/// What would run with these files, in the folder's order.
fn gathered<D: Definition>(files: &OrderedMap<Vec<D>>) -> Vec<(String, Vec<D>)> {
    let mut gathered: Vec<(String, Vec<D>)> = (files.iter())
        .map(|(name, definitions)| (name.clone(), definitions.clone()))
        .collect();
    gathered.sort_by(|(left, _), (right, _)| locale_compare(left, right));
    gathered
}

fn refusal(problems: Vec<WorkflowDefinitionProblem>) -> WorkflowDefinitionChangeResult {
    WorkflowDefinitionChangeResult {
        changed: false,
        problems,
    }
}

impl<D: Definition> Inner<D> {
    /// A file not taken in once since the server started has its definitions missing, not removed.
    fn lacks_file(&self, files: &OrderedMap<Vec<D>>) -> bool {
        let unread = lock(&self.unread);
        let shown = lock(&self.shown);
        unread
            .iter()
            .chain(shown.broken.keys())
            .chain(shown.held.keys())
            .any(|name| !files.has(name))
    }

    fn report(&self) {
        let problems: Vec<String> = {
            let shown = lock(&self.shown);
            (shown.broken.values())
                .chain(shown.held.values().flatten())
                .chain(&shown.misnamed)
                .chain(&shown.between)
                .map(told)
                .collect()
        };
        let problem = (!problems.is_empty()).then(|| problems.join("\n"));
        self.state.send_modify(|current| {
            current.revision += 1;
            current.problem = problem;
        });
    }

    async fn current(&self) -> Arc<dyn WorkflowsService> {
        let mut ready = self.ready.subscribe();
        match ready.wait_for(Option::is_some).await {
            Ok(service) => match service.clone() {
                Some(service) => service,
                None => Arc::new(disabled()),
            },
            // The sender is part of `self`, so it outlives this wait.
            Err(_) => Arc::new(disabled()),
        }
    }

    /// Every name in the folder, or the one file.
    async fn entries(&self) -> io::Result<Vec<String>> {
        let files = &self.options.files;
        if self.single {
            let found = files.exists(&self.options.target).await?;
            return Ok(found
                .then(|| basename(&self.options.target))
                .into_iter()
                .collect());
        }
        // A folder that is not there yet is empty. One that cannot be read just now is not: it
        // fails, and what was loaded stays.
        if !files.exists(&self.directory).await? {
            return Ok(Vec::new());
        }
        let mut names = files.read_directory(&self.directory).await?;
        names.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
        Ok(names)
    }

    async fn names(&self) -> io::Result<Vec<String>> {
        let mut names = self.entries().await?;
        names.retain(|name| is_definition_file(name));
        Ok(names)
    }

    /// A fresh engine for these definitions in its own scope, or what stopped it.
    async fn build(
        &self,
        folder: &mut Folder<D>,
        definitions: Vec<D>,
        before: Option<Vec<D>>,
    ) -> Result<Arc<dyn WorkflowsService>, String> {
        folder.imported = true;
        let engine = self.options.engine.build(definitions, before).await?;
        let service = engine.service();
        folder.engine = Some(engine);
        Ok(service)
    }

    /// Replace the engine. The answer is why the new one did not start.
    async fn boot(
        &self,
        folder: &mut Folder<D>,
        definitions: Vec<D>,
        before: Option<Vec<D>>,
    ) -> Option<String> {
        self.ready.send_replace(None);
        let _settle = Settle(&self.ready);
        let previous = std::mem::take(&mut folder.running);
        if let Some(engine) = folder.engine.take() {
            engine.close().await;
        }
        if definitions.is_empty() && !folder.imported && !(self.options.kept)().await {
            self.ready.send_replace(Some(Arc::new(disabled())));
            return None;
        }
        let cause = match self.build(folder, definitions.clone(), before).await {
            Ok(service) => {
                if !definitions.is_empty() {
                    let workflows: Vec<String> = (definitions.iter())
                        .map(|d| engine_tag(d.name(), d.version()))
                        .collect();
                    eprintln!(
                        "Workflows registered directory={} workflows={}",
                        self.directory.display(),
                        workflows.join(",")
                    );
                }
                folder.running = definitions;
                self.ready.send_replace(Some(service));
                return None;
            }
            Err(cause) => cause,
        };
        // What ran before comes back, so definitions that cannot start take nothing down. Nor does
        // it clear a trigger, as the ones that did not start may define it.
        match self.build(folder, previous.clone(), Some(Vec::new())).await {
            Ok(service) => {
                folder.running = previous;
                self.ready.send_replace(Some(service));
            }
            // Nobody may be left waiting on an engine that never came up.
            Err(_) => {
                self.ready.send_replace(Some(Arc::new(disabled())));
            }
        }
        Some(format!("The workflow engine did not start: {cause}"))
    }

    async fn unfinished(&self, folder: &Folder<D>) -> Vec<UnfinishedRun> {
        if folder.running.is_empty() {
            return Vec::new();
        }
        self.current().await.unfinished().await
    }

    /// The workflows the file at `from` defines, or what is wrong with it as the file `name`.
    async fn load(&self, from: PathBuf, name: &str) -> Result<Vec<D>, WorkflowDefinitionProblem> {
        let load = LOADS.fetch_add(1, Ordering::SeqCst) + 1;
        let loaded = (self.options.loader)
            .load_definitions(from.clone(), load)
            .await;
        loaded.map_err(|error| load_problem(&error, &from.to_string_lossy(), name))
    }

    fn retry_later(self: &Arc<Self>) {
        if self.retrying.swap(true, Ordering::SeqCst) {
            return;
        }
        let sleep = Arc::clone(&self.options.sleep);
        let weak = Arc::downgrade(self);
        self.fork(async move {
            sleep(LIST_RETRY).await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            inner.retrying.store(false, Ordering::SeqCst);
            inner.reload_now().await;
        });
    }

    fn fork(&self, work: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = lock(&self.tasks);
        tasks.retain(|task| !task.is_finished());
        // `close` sets the flag before it takes this list.
        if !self.closed.load(Ordering::SeqCst) {
            tasks.push(tokio::spawn(work).abort_handle());
        }
    }

    /// Run `work` while holding the lock. Waiting for the lock may be given up on; the work, once
    /// begun, runs to its end, since a dropped caller must not leave an engine half replaced.
    async fn locked<T: Send + 'static>(
        self: Arc<Self>,
        closed: T,
        work: impl FnOnce(Arc<Self>, OwnedMutexGuard<Folder<D>>) -> BoxFuture<'static, T>,
    ) -> T {
        let folder = Arc::clone(&self.folder).lock_owned().await;
        if self.closed.load(Ordering::SeqCst) {
            return closed;
        }
        match tokio::spawn(work(Arc::clone(&self), folder)).await {
            Ok(done) => done,
            Err(error) => {
                eprintln!("Reloading workflow definitions failed cause={error}");
                closed
            }
        }
    }

    fn reload_now(self: Arc<Self>) -> BoxFuture<'static, ()> {
        self.locked((), |inner, mut folder| {
            async move {
                inner.reload(&mut folder).await;
            }
            .boxed()
        })
        .boxed()
    }

    /// Take in what changed in the folder, and run the result unless something is wrong with it.
    /// False when the folder could not be listed.
    async fn reload(self: &Arc<Self>, folder: &mut Folder<D>) -> bool {
        let Ok(listed) = self.entries().await else {
            eprintln!("The workflows folder could not be read; its workflows stay as they are");
            if self.ready.borrow().is_none() {
                lock(&self.unread).insert(self.directory.to_string_lossy().into_owned());
            }
            self.retry_later();
            return false;
        };
        let present: Vec<String> = (listed.iter())
            .filter(|name| is_definition_file(name))
            .cloned()
            .collect();
        // A leading dot keeps a file out on purpose; any other code file left out is a surprise.
        let misnamed: Vec<WorkflowDefinitionProblem> = (listed.iter())
            .filter(|name| is_code_file(name) && !is_definition_file(name))
            .map(|name| WorkflowDefinitionProblem {
                message: format!("It is not loaded. {NAMING}"),
                file: Some(name.clone()),
                line: None,
            })
            .collect();
        let was_misnamed = std::mem::replace(&mut lock(&self.shown).misnamed, misnamed.clone());
        let joined = |problems: &[WorkflowDefinitionProblem]| {
            let files: Vec<&str> = (problems.iter())
                .filter_map(|problem| problem.file.as_deref())
                .collect();
            files.join("/")
        };
        let renamed = joined(&misnamed) != joined(&was_misnamed);
        let mut changed = false;
        for problem in &misnamed {
            if !was_misnamed.iter().any(|known| known.file == problem.file) {
                eprintln!(
                    "A file in the workflows folder is not loaded because of its name: {}",
                    told(problem)
                );
            }
        }
        for name in &present {
            let file = self.directory.join(name);
            let Ok(source) = self.options.files.read_file_string(&file).await else {
                lock(&self.unread).insert(name.clone());
                continue;
            };
            lock(&self.unread).remove(name);
            if folder.seen.get(name) == Some(&source) {
                continue;
            }
            folder.seen.insert(name.clone(), source);
            changed = true;
            match self.load(file, name).await {
                Err(problem) => {
                    eprintln!(
                        "A workflow definitions file was not loaded: {}",
                        told(&problem)
                    );
                    lock(&self.shown).broken.set(name, problem);
                    folder.pending.delete(name);
                }
                Ok(definitions) => {
                    lock(&self.shown).broken.delete(name);
                    folder.pending.set(name, Some(definitions));
                }
            }
        }
        let unread_names: Vec<String> = lock(&self.unread).iter().cloned().collect();
        let mut removed: Vec<String> = (folder.seen.keys())
            .chain(unread_names.iter())
            .filter(|known| !present.contains(known))
            .cloned()
            .collect();
        removed.sort();
        removed.dedup();
        for name in removed {
            folder.seen.remove(&name);
            lock(&self.unread).remove(&name);
            folder.pending.set(&name, None);
            lock(&self.shown).broken.delete(&name);
            changed = true;
        }
        // Asked again while something stands between files: the runs that held a version may be
        // over.
        let settled = {
            let shown = lock(&self.shown);
            !changed && shown.between.is_empty() && shown.held.is_empty()
        };
        if settled {
            if renamed {
                self.report();
            }
            return true;
        }
        let runs = self.unfinished(folder).await;
        // A change that clashes is held back like a file that does not load: that file keeps its
        // last good version, a new one stays out, and every other change is taken.
        let good = lock(&self.shown).good.clone();
        let mut held: OrderedMap<Vec<WorkflowDefinitionProblem>> = OrderedMap::default();
        let mut next;
        let mut problems: Vec<Problem>;
        loop {
            next = good.clone();
            for (name, definitions) in folder.pending.iter() {
                if held.has(name) {
                    continue;
                }
                match definitions {
                    None => next.delete(name),
                    Some(definitions) => next.set(name, definitions.clone()),
                }
            }
            problems = definition_problems(&gathered(&next), &runs, &good);
            let mut blamed = false;
            for Problem {
                problem,
                files,
                clash,
            } in &problems
            {
                let changing: Vec<&String> = (files.iter())
                    .filter(|name| folder.pending.has(name) && !held.has(name))
                    .collect();
                // Between new files that define the same workflow, the first in the folder's order
                // stays.
                let kept = usize::from(*clash && changing.len() == files.len());
                for name in changing.into_iter().skip(kept) {
                    let mut reasons = held.get(name).cloned().unwrap_or_default();
                    reasons.push(WorkflowDefinitionProblem {
                        file: Some(name.clone()),
                        ..problem.clone()
                    });
                    held.set(name, reasons);
                    blamed = true;
                }
            }
            if !blamed {
                break;
            }
        }
        lock(&self.shown).held = held.clone();
        if !held.is_empty() {
            let told: Vec<String> = held.values().flatten().map(told).collect();
            eprintln!(
                "Some workflow definition changes were not taken: {}",
                told.join("; ")
            );
        }
        // What is left was so before any of these changes, so it holds none of them back.
        let mut standing: Vec<WorkflowDefinitionProblem> =
            problems.into_iter().map(|entry| entry.problem).collect();
        if !standing.is_empty() {
            let told: Vec<String> = standing.iter().map(told).collect();
            eprintln!("Workflow definitions have problems: {}", told.join("; "));
        }
        let taking: Vec<String> = (folder.pending.iter())
            .filter(|(name, _)| !held.has(name))
            .map(|(name, _)| name.clone())
            .collect();
        // An engine that did not start is tried again, as the runs it tripped on may have ended.
        if taking.is_empty() && !folder.unstarted {
            lock(&self.shown).between = standing;
            self.report();
            return true;
        }
        lock(&self.shown).good = next.clone();
        for name in &taking {
            folder.pending.delete(name);
        }
        let definitions = (gathered(&next).into_iter())
            .flat_map(|(_, definitions)| definitions)
            .collect();
        let before = if self.lacks_file(&next) {
            Some((good.values()).flatten().cloned().collect())
        } else {
            None
        };
        let failed = self.boot(folder, definitions, before).await;
        folder.unstarted = failed.is_some();
        if let Some(message) = failed {
            standing.push(WorkflowDefinitionProblem::new(message));
        }
        lock(&self.shown).between = standing;
        self.report();
        true
    }

    fn alone(&self) -> WorkflowDefinitionProblem {
        WorkflowDefinitionProblem::new(format!(
            "This server reads its workflows from {} alone.",
            self.options.target.display()
        ))
    }

    /// Why `name` cannot be a file here, if it cannot.
    fn refused(&self, name: &str) -> Option<WorkflowDefinitionProblem> {
        if self.single && name != basename(&self.options.target) {
            return Some(self.alone());
        }
        (!is_definition_file(name)).then(|| WorkflowDefinitionProblem::new(NAMING))
    }

    /// What is wrong with the folder once `change` is made to the files that load.
    async fn would_break(
        &self,
        folder: &Folder<D>,
        change: impl FnOnce(&mut OrderedMap<Vec<D>>),
    ) -> Vec<WorkflowDefinitionProblem> {
        let good = lock(&self.shown).good.clone();
        let mut files = good.clone();
        change(&mut files);
        let runs = self.unfinished(folder).await;
        (definition_problems(&gathered(&files), &runs, &good).into_iter())
            .map(|entry| entry.problem)
            .collect()
    }

    /// What keeps a change to the file `name` from running, once it is made on disk.
    async fn taken(
        self: &Arc<Self>,
        folder: &mut Folder<D>,
        name: &str,
    ) -> WorkflowDefinitionChangeResult {
        let listed = self.reload(folder).await;
        let problems = if listed {
            let shown = lock(&self.shown);
            (shown.broken.get(name).into_iter())
                .chain(shown.held.get(name).into_iter().flatten())
                .chain(&shown.between)
                .cloned()
                .collect()
        } else {
            vec![WorkflowDefinitionProblem::new(format!(
                "{} could not be read just now, so the change does not run yet.",
                self.directory.display()
            ))]
        };
        WorkflowDefinitionChangeResult {
            changed: true,
            problems,
        }
    }

    async fn save(
        self: &Arc<Self>,
        folder: &mut Folder<D>,
        name: &str,
        source: &str,
    ) -> WorkflowDefinitionChangeResult {
        if let Some(no) = self.refused(name) {
            return refusal(vec![no]);
        }
        let files = &self.options.files;
        let file = self.directory.join(name);
        // Beside the real file, so what it imports resolves the same way. The dot keeps it out.
        let extension = name
            .rfind('.')
            .map_or("", |at| name.get(at..).unwrap_or_default());
        let draft = self.directory.join(format!(
            ".{name}.check-{}{extension}",
            LOADS.load(Ordering::SeqCst) + 1
        ));
        let written = files.write_file_string(&draft, source).await;
        let checked = match written {
            Ok(()) => self.load(draft.clone(), name).await,
            Err(error) => Err(WorkflowDefinitionProblem::new(format!(
                "Could not write in {}: {error}",
                self.directory.display()
            ))),
        };
        let _ = files.remove(&draft).await;
        let definitions = match checked {
            Ok(definitions) => definitions,
            Err(problem) => return refusal(vec![problem]),
        };
        let problems = self
            .would_break(folder, |files| files.set(name, definitions))
            .await;
        if !problems.is_empty() {
            return refusal(problems);
        }
        if let Err(error) = files.write_file_string(&file, source).await {
            return refusal(vec![WorkflowDefinitionProblem::new(format!(
                "Could not write {}: {error}",
                file.display()
            ))]);
        }
        self.taken(folder, name).await
    }

    async fn remove(
        self: &Arc<Self>,
        folder: &mut Folder<D>,
        name: &str,
    ) -> WorkflowDefinitionChangeResult {
        let no = if self.single {
            Some(self.alone())
        } else {
            self.refused(name)
        };
        if let Some(no) = no {
            return refusal(vec![no]);
        }
        let problems = self.would_break(folder, |files| files.delete(name)).await;
        if !problems.is_empty() {
            return refusal(problems);
        }
        let file = self.directory.join(name);
        if let Err(error) = self.options.files.remove(&file).await {
            return refusal(vec![WorkflowDefinitionProblem::new(format!(
                "Could not delete {name}: {error}"
            ))]);
        }
        self.taken(folder, name).await
    }

    async fn read(&self) -> WorkflowDefinitionFiles {
        let mut files = Vec::new();
        for name in self.names().await.unwrap_or_default() {
            let file = self.directory.join(&name);
            let source = self.options.files.read_file_string(&file).await;
            let source = source.unwrap_or_default();
            let shown = lock(&self.shown);
            let workflows = (shown.good.get(&name).into_iter().flatten())
                .map(|d| engine_tag(d.name(), d.version()))
                .collect();
            let problems = (shown.broken.get(&name).into_iter())
                .chain(shown.held.get(&name).into_iter().flatten())
                .cloned()
                .collect();
            files.push(WorkflowDefinitionFile {
                name,
                source,
                workflows,
                problems,
            });
        }
        let at = self.state.borrow().clone();
        let shown = lock(&self.shown);
        // A file held back after it was deleted has no entry of its own to say so.
        let gone = (shown.held.iter())
            .filter(|(name, _)| !files.iter().any(|file| file.name == **name))
            .flat_map(|(_, problems)| problems);
        let problems = (shown.misnamed.iter())
            .chain(&shown.between)
            .chain(gone)
            .cloned()
            .collect();
        WorkflowDefinitionFiles {
            directory: self.directory.to_string_lossy().into_owned(),
            single: self.single,
            files,
            problems,
            revision: at.revision,
            problem: at.problem,
        }
    }
}

/// The runtime's `Workflows` and `WorkflowDefinitions`.
pub struct Runtime<D>(Arc<Inner<D>>);

impl<D> Clone for Runtime<D> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// `make`. It comes back once the folder has been read and its engine runs.
pub async fn make<D: Definition>(options: RuntimeOptions<D>) -> Runtime<D> {
    let target = std::path::absolute(&options.target).unwrap_or_else(|_| options.target.clone());
    let single = is_definition_file(&basename(&target));
    let directory = match target.parent() {
        Some(parent) if single => parent.to_path_buf(),
        _ => target.clone(),
    };
    let options = RuntimeOptions { target, ..options };
    let _ = options.files.make_directory(&directory).await;
    // The folder, not a file: an editor that saves by renaming replaces the file it was watching.
    // Watched before the first read, so a change in between is not lost.
    let watched = options.files.watch(&directory);
    let inner = Arc::new(Inner {
        folder: Arc::new(tokio::sync::Mutex::new(Folder {
            engine: None,
            running: Vec::new(),
            imported: false,
            unstarted: false,
            seen: HashMap::new(),
            pending: OrderedMap::default(),
        })),
        shown: Mutex::new(Shown {
            good: OrderedMap::default(),
            broken: OrderedMap::default(),
            held: OrderedMap::default(),
            between: Vec::new(),
            misnamed: Vec::new(),
        }),
        ready: watch::Sender::new(None),
        state: watch::Sender::new(Revision::default()),
        retrying: AtomicBool::new(false),
        closed: AtomicBool::new(false),
        tasks: Mutex::new(Vec::new()),
        unread: Mutex::new(HashSet::new()),
        options,
        directory,
        single,
    });
    Arc::clone(&inner).reload_now().await;
    // No file defines anything yet, though runs kept from before may still be read.
    Arc::clone(&inner)
        .locked((), |inner, mut folder| {
            async move {
                if inner.ready.borrow().is_none() {
                    let before = inner.lacks_file(&lock(&inner.shown).good).then(Vec::new);
                    inner.boot(&mut folder, Vec::new(), before).await;
                }
            }
            .boxed()
        })
        .await;
    watch_folder(&inner, watched);
    retry_held(&inner);
    Runtime(inner)
}

fn watch_folder<D: Definition>(
    inner: &Arc<Inner<D>>,
    watched: Result<BoxStream<'static, ()>, String>,
) {
    let mut changes = match watched {
        Ok(changes) => changes,
        Err(cause) => {
            eprintln!("Workflow definitions are not watched for changes cause={cause}");
            return;
        }
    };
    let sleep = Arc::clone(&inner.options.sleep);
    let weak: Weak<Inner<D>> = Arc::downgrade(inner);
    inner.fork(async move {
        while changes.next().await.is_some() {
            loop {
                tokio::select! {
                    biased;
                    next = changes.next() => if next.is_none() { break },
                    () = sleep(RELOAD_SETTLE) => break,
                }
            }
            let Some(inner) = weak.upgrade() else {
                return;
            };
            inner.reload_now().await;
        }
    });
}

fn retry_held<D: Definition>(inner: &Arc<Inner<D>>) {
    let sleep = Arc::clone(&inner.options.sleep);
    let weak = Arc::downgrade(inner);
    inner.fork(async move {
        loop {
            sleep(HELD_RETRY).await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            if !lock(&inner.shown).held.is_empty() {
                inner.reload_now().await;
            }
        }
    });
}

impl<D: Definition> Runtime<D> {
    /// The end of the scope `make` ran in: nothing is watched or retried from here on, and the
    /// engine is closed once a reload under way is over.
    pub async fn close(&self) {
        let inner = &self.0;
        inner.closed.store(true, Ordering::SeqCst);
        for task in lock(&inner.tasks).drain(..) {
            task.abort();
        }
        let mut folder = Arc::clone(&inner.folder).lock_owned().await;
        folder.running = Vec::new();
        if let Some(engine) = folder.engine.take() {
            engine.close().await;
        }
    }

    /// A watcher outlives the engine it began on: each reload hands it the next one's stream.
    fn followed(
        &self,
        pick: fn(&dyn WorkflowsService) -> BoxStream<'static, Value>,
    ) -> BoxStream<'static, (Value, Revision)> {
        let states = self.0.state.subscribe();
        stream::unfold(
            (Arc::clone(&self.0), states, None),
            move |(inner, mut states, mut on)| async move {
                loop {
                    let Some((at, values)) = on.as_mut() else {
                        let at: Revision = states.borrow_and_update().clone();
                        let service = tokio::select! {
                            biased;
                            Ok(()) = states.changed() => continue,
                            service = inner.current() => service,
                        };
                        on = Some((at, Some(pick(service.as_ref()))));
                        continue;
                    };
                    let next = async {
                        match values.as_mut() {
                            Some(values) => values.next().await,
                            None => std::future::pending().await,
                        }
                    };
                    tokio::select! {
                        biased;
                        changed = states.changed() => {
                            changed.ok()?;
                            on = None;
                        }
                        value = next => match value {
                            Some(value) => {
                                let at = at.clone();
                                return Some(((value, at), (inner, states, on)));
                            }
                            None => *values = None,
                        },
                    }
                }
            },
        )
        .boxed()
    }
}

macro_rules! forward {
    ($($name:ident($($arg:ident: $type:ty),*) -> $output:ty;)*) => {
        $(
            fn $name<'a>(&'a self, $($arg: $type),*) -> $output {
                async move { self.0.current().await.$name($($arg),*).await }.boxed()
            }
        )*
    };
}

impl<D: Definition> WorkflowsService for Runtime<D> {
    forward! {
        start(workflow: &'a str, input: Value, options: StartOptions) -> Reply<'a, StartResult>;
        signal(address: SignalAddress, value: Value, options: SignalOptions) -> Reply<'a, SignalOutcome>;
        answer(run_id: &'a str, name: &'a str, value: Value) -> Reply<'a, ()>;
        resume(run_id: &'a str) -> Reply<'a, ()>;
        cancel(run_id: &'a str, reason: Option<&'a str>) -> Reply<'a, ()>;
        get(run_id: &'a str) -> Reply<'a, Value>;
        list(filter: Option<ListFilter>) -> Reply<'a, Vec<Value>>;
        questions() -> Reply<'a, Vec<Value>>;
        unfinished() -> BoxFuture<'a, Vec<UnfinishedRun>>;
        hooks() -> Reply<'a, Vec<Value>>;
        deliver(delivery: Delivery) -> Reply<'a, Option<StartResult>>;
        stored(prefix: &'a str) -> Reply<'a, Vec<StoredValue>>;
        store_set(key: &'a str, value: Value) -> Reply<'a, ()>;
        store_delete(key: &'a str) -> Reply<'a, ()>;
        sweep() -> Reply<'a, ()>;
    }

    fn wait_for<'a>(&'a self, run_id: &'a str, done: RunPredicate) -> Reply<'a, Value> {
        async move {
            // A reload replaces the engine, and a wait on the old one would never hear of the run
            // again.
            loop {
                // Noted before the engine is read, so a reload that lands in between is still
                // heard of.
                let mut states = self.0.state.subscribe();
                let live = self.0.current().await;
                tokio::select! {
                    biased;
                    waited = live.wait_for(run_id, Arc::clone(&done)) => return waited,
                    Ok(()) = states.changed() => {}
                }
            }
        }
        .boxed()
    }

    fn watch(&self) -> BoxStream<'static, Value> {
        self.followed(|live| live.watch())
            .map(|(mut snapshot, at)| {
                if let Some(snapshot) = snapshot.as_object_mut() {
                    let definition = serde_json::json!({
                        "revision": at.revision,
                        "problem": at.problem,
                    });
                    snapshot.insert("definition".to_owned(), definition);
                }
                snapshot
            })
            .boxed()
    }

    fn counts(&self) -> BoxStream<'static, Value> {
        self.followed(|live| live.counts())
            .map(|(counts, _)| counts)
            .boxed()
    }
}

impl<D: Definition> WorkflowDefinitions for Runtime<D> {
    fn read<'a>(&'a self) -> BoxFuture<'a, WorkflowDefinitionFiles> {
        self.0.read().boxed()
    }

    fn save<'a>(
        &'a self,
        name: &'a str,
        source: &'a str,
    ) -> BoxFuture<'a, WorkflowDefinitionChangeResult> {
        let (name, source) = (name.to_owned(), source.to_owned());
        let off = refusal(vec![WorkflowDefinitionProblem::new(OFF)]);
        Arc::clone(&self.0)
            .locked(off, move |inner, mut folder| {
                async move { inner.save(&mut folder, &name, &source).await }.boxed()
            })
            .boxed()
    }

    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, WorkflowDefinitionChangeResult> {
        let name = name.to_owned();
        let off = refusal(vec![WorkflowDefinitionProblem::new(OFF)]);
        Arc::clone(&self.0)
            .locked(off, move |inner, mut folder| {
                async move { inner.remove(&mut folder, &name).await }.boxed()
            })
            .boxed()
    }
}
