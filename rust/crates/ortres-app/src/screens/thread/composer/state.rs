//! The state behind the message box of one thread, and behind the cards and lists around it.
//!
//! It outlives the page: a draft and a message on its way stay when the user opens another
//! thread, and every part of the page, or of several pages, gets the same [`Composer`] from
//! [`for_context`].

use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::composer_context_legacy::upgrade_legacy_context_message::format_composer_context_reference;
use ortres_shared::composer_context_references::collect_composer_context_references;
use ortres_shared::prompt_links::{prompt_link, prompt_link_repository, prompt_link_with_context};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::*;
use ortres_client::composer_dispatch::ActiveTurnComposerAction;
use ortres_client::composer_pull_requests::repository_selector;
use ortres_client::connection::ConnectionStatus;
use ortres_client::store::{Row, ShellState, ThreadState};
use serde_json::{Value, json};

use super::super::draft_id;
use super::draft::{Draft, DraftAttachment, Notice};
use super::history::Recalled;
use super::menu::Menu;
use super::model::Picks;
use super::popup::{Popup, PopupKind};
use super::profile::Profiles;
use super::side::seeded_model;
use super::strings as copy;
use super::suggestion::Suggestion;
use super::thread_info::ThreadInfo;
use crate::data::{ORCHESTRATION_OPERATE, PermissionStatus};
use crate::live::Live;
use crate::screens::pull_requests::list::parts::with_query;
use crate::screens::thread::banners::state::Banners;
use crate::screens::thread::git::bar::BranchBar;
use crate::screens::thread::page::{NewThread, ThreadContext, ThreadEvent};
use crate::screens::thread::queue::stash;
use crate::screens::thread::queue::state::Queue;
use crate::screens::thread::requests::state::Requests;
use crate::screens::thread::timeline::rewind::Rewinding;
use crate::screens::thread::voice::Voice;

/// `(environment id, thread id)`; both are empty for the new thread.
type Key = (String, String);

/// The composers of every window. One with nothing in it goes once its page is closed.
#[derive(Default)]
struct Composers(HashMap<(WindowId, Key), Entity<Composer>>);

impl Global for Composers {}

/// What was typed into boxes of a window that is closed, until a composer for it is made again.
#[derive(Default)]
struct Closed(HashMap<(Key, BoxId), Typed>);

/// What another page puts into the box of New thread.
pub struct Handover {
    pub project: String,
    pub prompt: String,
    /// `ComposerContextRecord`s; one replaces a held record with the same id.
    pub contexts: Vec<Value>,
    /// The checkout the thread works in, when one was prepared for it.
    pub checkout: Option<Checkout>,
}

pub struct Checkout {
    /// The id the server prepared the checkout for.
    pub thread_id: String,
    pub branch: String,
    pub worktree_path: Option<String>,
    /// The address of the pull request that was checked out.
    pub pull_request: String,
}

/// The preference that holds, by project, the pull request a new thread was opened on
/// (`checkoutPullRequest`). The thread is linked to it when its first message is sent from
/// that branch, also after a restart.
const CHECKOUTS: &str = "nativeCheckoutPullRequests";

pub(super) fn checkout_of(project: &str, cx: &App) -> Option<(String, String)> {
    let held = preference(cx, CHECKOUTS)?.get(project)?;
    let text = |key: &str| Some(held.get(key)?.as_str()?.to_owned());
    text("branch").zip(text("url"))
}

pub(super) fn keep_checkout(project: &str, held: Option<(&str, &str)>, cx: &mut App) {
    let all = preference(cx, CHECKOUTS).and_then(Value::as_object);
    let mut all = all.cloned().unwrap_or_default();
    match held {
        Some((branch, url)) => {
            all.insert(project.to_owned(), json!({ "branch": branch, "url": url }));
        }
        None => {
            if all.remove(project).is_none() {
                return;
            }
        }
    }
    // The link still happens; only a restart would miss it.
    let _ = crate::live::save_preferences(cx, &[(CHECKOUTS, Value::Object(all))]);
}

/// Opens New thread for a project with `handover` added to what its box holds, as the web's
/// `writeHandoffToComposer` does.
pub fn open_new_thread(handover: Handover, window: &mut Window, cx: &mut App) {
    let key = Key::default();
    let id = (window.window_handle().window_id(), key.clone());
    let thread_id = handover.checkout.as_ref().map(|it| it.thread_id.clone());
    if let Some(id) = &thread_id {
        // The setup of the checkout runs in terminals under this id.
        draft_id::set(id.clone(), cx);
    }
    if let Some(checkout) = &handover.checkout {
        let held = (checkout.branch.as_str(), checkout.pull_request.as_str());
        keep_checkout(&handover.project, Some(held), cx);
    }
    let held = cx.default_global::<Composers>().0.get(&id).cloned();
    if let Some(composer) = held {
        composer.update(cx, |composer, cx| {
            // Without a checkout, a message that did not go out keeps its id, and with it the
            // draft's terminals.
            composer.new_thread_id = thread_id.or(composer.new_thread_id.take());
            composer.hand(&handover.prompt, &handover.contexts, window, cx);
        });
    } else {
        let closed = cx.default_global::<Closed>();
        let typed = closed.0.entry((key, BoxId::Thread)).or_default();
        typed.new_thread_id = thread_id.or(typed.new_thread_id.take());
        replace_records(&mut typed.contexts, &handover.contexts);
        typed.text = handed_text(&typed.text, &handover.prompt, &handover.contexts).into();
    }
    let mut query = vec![("project", handover.project.as_str())];
    if let Some(checkout) = &handover.checkout {
        query.push(("branch", &checkout.branch));
        query.push(("envMode", "local"));
        if let Some(path) = &checkout.worktree_path {
            query.push(("worktreePath", path));
        }
    }
    crate::shell::navigate(with_query("/new", &query), cx);
}

fn replace_records(held: &mut Vec<Value>, added: &[Value]) {
    held.retain(|record| {
        added
            .iter()
            .all(|new| new["contextId"] != record["contextId"])
    });
    held.extend_from_slice(added);
}

/// `appendHandoff` and `ensureInlineContextReferences`: the prompt as a paragraph of its own,
/// unless it is already there, then a reference for each record the text does not have.
pub(super) fn handed_text(existing: &str, prompt: &str, records: &[Value]) -> String {
    let mut words = existing.to_owned();
    for reference in collect_composer_context_references(existing).iter().rev() {
        words.replace_range(reference.range.clone(), "");
    }
    let added = prompt.trim();
    let repeat = words.split("\n\n").any(|part| part.trim() == added);
    let mut text = existing.to_owned();
    if !added.is_empty() && !repeat {
        let kept = existing.trim_end();
        text = if kept.is_empty() {
            added.to_owned()
        } else {
            format!("{kept}\n\n{added}")
        };
    }
    for record in records {
        let referenced = collect_composer_context_references(&text)
            .iter()
            .any(|reference| record["contextId"] == *reference.context_id);
        if referenced {
            continue;
        }
        if !text.is_empty() && !text.ends_with(char::is_whitespace) {
            text.push(' ');
        }
        text.push_str(&format_composer_context_reference(record));
        text.push(' ');
    }
    text
}

impl Global for Closed {}

#[derive(Default)]
struct Typed {
    new_thread_id: Option<String>,
    text: SharedString,
    attachments: Vec<DraftAttachment>,
    next_attachment: u64,
    contexts: Vec<Value>,
    fresh_session: bool,
    reply_to: Option<Value>,
    machine: Option<String>,
    place: Option<NewThread>,
    picks: Picks,
}

/// What New thread was set up with while its message is not sent, for the next page that shows
/// it: an address without a project would start over in the one last worked in.
pub fn kept_place(window: AnyWindowHandle, cx: &App) -> Option<NewThread> {
    let key = Key::default();
    let id = (window.window_id(), key.clone());
    let held = cx.try_global::<Composers>();
    let (machine, place) = if let Some(composer) = held.and_then(|held| held.0.get(&id)) {
        let composer = composer.read(cx);
        let draft = composer.drafts.get(&BoxId::Thread)?;
        if draft.is_disposable(cx) {
            return None;
        }
        (&composer.machine, &composer.place)
    } else {
        let typed = cx.try_global::<Closed>()?.0.get(&(key, BoxId::Thread))?;
        (&typed.machine, &typed.place)
    };
    let active = Live::get(cx)
        .and_then(Live::data)
        .and_then(|data| data.active_id());
    // A project belongs to one machine.
    (active.is_none() || *machine == active)
        .then(|| place.clone())
        .flatten()
}

/// Holds `composer` as [`for_context`] does, for a test that made one by itself.
#[cfg(test)]
pub(crate) fn hold(composer: &Entity<Composer>, window: &Window, cx: &mut App) {
    let id = (
        window.window_handle().window_id(),
        composer.read(cx).key.clone(),
    );
    let held = &mut cx.default_global::<Composers>().0;
    held.insert(id, composer.clone());
}

/// Lets the composers of a closed window go, and keeps what was typed.
pub fn release(cx: &mut App) {
    let held = std::mem::take(&mut cx.default_global::<Composers>().0);
    let mut closed = std::mem::take(&mut cx.default_global::<Closed>().0);
    for ((_, key), composer) in held {
        let composer = composer.read(cx);
        for (id, draft) in &composer.drafts {
            let text = draft.text(cx);
            if text.is_empty() && draft.attachments.is_empty() && draft.reply_to.is_none() {
                continue;
            }
            let typed = Typed {
                new_thread_id: composer.new_thread_id.clone(),
                text,
                attachments: draft.attachments.clone(),
                next_attachment: composer.next_attachment,
                contexts: draft.contexts.clone(),
                fresh_session: draft.fresh_session,
                reply_to: draft.reply_to.clone(),
                machine: composer.machine.clone(),
                place: composer.place.clone(),
                picks: composer.picks.kept(),
            };
            closed.insert((key.clone(), id.clone()), typed);
        }
    }
    cx.set_global(Closed(closed));
    write_drafts(cx);
}

/// Where the message box's unsent text is kept between runs of the app.
#[derive(Clone)]
struct DraftFile {
    path: PathBuf,
    /// The newest snapshot taken; a write of an older one is skipped.
    latest: Arc<AtomicU64>,
    /// Serializes writes to the file, including the one at quit.
    writes: Arc<Mutex<()>>,
}

impl Global for DraftFile {}

struct DraftSnapshot {
    file: DraftFile,
    drafts: Vec<Value>,
    sequence: u64,
}

/// Whether the last draft save failed, so a run of failures is reported once.
#[derive(Default)]
struct DraftSaveFailure(bool);

impl Global for DraftSaveFailure {}

/// How long typing must pause before the drafts are written.
const DRAFT_SAVE_AFTER: Duration = Duration::from_millis(400);

/// Reads the drafts of the last run from `path`, and writes them there after typing pauses and
/// when the app quits. Attachments are not kept: they are held in memory only.
pub fn keep_drafts(path: PathBuf, cx: &mut App) {
    let stored = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<Vec<Value>>(&text).ok(),
        Err(error) => (error.kind() == std::io::ErrorKind::NotFound).then(Vec::new),
    };
    // A file that cannot be read is left alone rather than written over.
    let Some(stored) = stored else {
        return;
    };
    let closed = cx.default_global::<Closed>();
    for draft in stored {
        let text = |name: &str| draft[name].as_str().map(str::to_owned);
        let key = (
            text("environment").unwrap_or_default(),
            text("thread").unwrap_or_default(),
        );
        let typed = Typed {
            new_thread_id: text("newThreadId"),
            text: text("text").unwrap_or_default().into(),
            attachments: Vec::new(),
            next_attachment: draft["nextAttachment"].as_u64().unwrap_or_default(),
            contexts: draft["contexts"].as_array().cloned().unwrap_or_default(),
            fresh_session: draft["freshSession"] == true,
            reply_to: Some(draft["replyTo"].clone()).filter(|reply| !reply.is_null()),
            machine: text("machine"),
            place: serde_json::from_value(draft["place"].clone()).ok(),
            picks: Picks::new(
                Some(draft["model"].clone()).filter(Value::is_object),
                text("runtimeMode"),
                Some(draft["profile"].clone()).filter(Value::is_object),
            ),
        };
        closed.0.insert((key, BoxId::Thread), typed);
    }
    cx.set_global(DraftFile {
        path,
        latest: Arc::new(AtomicU64::new(0)),
        writes: Arc::new(Mutex::new(())),
    });
    cx.on_app_quit(|cx| {
        write_drafts(cx);
        async {}
    })
    .detach();
}

fn stored_draft(key: &Key, typed: &Typed) -> Value {
    json!({
        "environment": key.0,
        "thread": key.1,
        "newThreadId": typed.new_thread_id,
        "text": typed.text.as_ref(),
        "nextAttachment": typed.next_attachment,
        "contexts": typed.contexts,
        "freshSession": typed.fresh_session,
        "replyTo": typed.reply_to,
        "machine": typed.machine,
        "place": typed.place,
        "model": typed.picks.model,
        "runtimeMode": typed.picks.runtime_mode,
        "profile": typed.picks.profile,
    })
}

fn write_drafts(cx: &mut App) {
    let Some(snapshot) = take_draft_snapshot(cx) else {
        return;
    };
    if let Err(error) = write_snapshot(snapshot) {
        eprintln!("Could not keep the message drafts: {error}");
    }
}

fn take_draft_snapshot(cx: &App) -> Option<DraftSnapshot> {
    let file = cx.try_global::<DraftFile>()?.clone();
    let mut drafts: HashMap<Key, Value> = HashMap::new();
    let closed = cx.try_global::<Closed>().into_iter();
    for ((key, id), typed) in closed.flat_map(|closed| &closed.0) {
        if *id == BoxId::Thread {
            drafts.insert(key.clone(), stored_draft(key, typed));
        }
    }
    let held = cx.try_global::<Composers>().into_iter();
    for ((_, key), composer) in held.flat_map(|held| &held.0) {
        let composer = composer.read(cx);
        let Some(draft) = composer.drafts.get(&BoxId::Thread) else {
            continue;
        };
        let typed = Typed {
            new_thread_id: composer.new_thread_id.clone(),
            text: draft.text(cx),
            attachments: Vec::new(),
            next_attachment: composer.next_attachment,
            contexts: draft.contexts.clone(),
            fresh_session: draft.fresh_session,
            reply_to: draft.reply_to.clone(),
            machine: composer.machine.clone(),
            place: composer.place.clone(),
            picks: composer.picks.kept(),
        };
        // An emptied box takes its draft along.
        if typed.text.is_empty() && typed.reply_to.is_none() {
            drafts.remove(key);
        } else {
            drafts.insert(key.clone(), stored_draft(key, &typed));
        }
    }
    let sequence = file.latest.fetch_add(1, Ordering::SeqCst) + 1;
    Some(DraftSnapshot {
        file,
        drafts: drafts.into_values().collect(),
        sequence,
    })
}

fn write_snapshot(snapshot: DraftSnapshot) -> std::io::Result<()> {
    let DraftSnapshot {
        file,
        drafts,
        sequence,
    } = snapshot;
    let _writing = file
        .writes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if sequence < file.latest.load(Ordering::SeqCst) {
        return Ok(());
    }
    write_file_string_atomically(&file.path, &Value::Array(drafts).to_string())
}

/// The text the box shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum BoxId {
    #[default]
    Thread,
    /// A queued message that is being rewritten.
    Queued,
    Answer {
        request_id: String,
        question_id: String,
    },
}

/// A new thread's message while it is not sent.
pub struct NewDraft {
    /// The environment its address names; empty for the app's own.
    pub environment: String,
    /// The id and name of its project.
    pub project: Option<(String, String)>,
    /// The first line of the text.
    pub preview: String,
    pub attachments: usize,
}

/// The threads of this window with something written and not sent, and the new threads' messages.
pub fn unsent(window: &Window, cx: &App) -> (HashSet<String>, Vec<NewDraft>) {
    let window = window.window_handle().window_id();
    let (mut threads, mut new) = (HashSet::new(), Vec::new());
    let held = cx.try_global::<Composers>().into_iter();
    for ((owner, key), composer) in held.flat_map(|held| &held.0) {
        let composer = composer.read(cx);
        let Some(draft) = composer.drafts.get(&BoxId::Thread) else {
            continue;
        };
        let text = draft.text(cx);
        if *owner != window || (text.trim().is_empty() && draft.attachments.is_empty()) {
            continue;
        }
        if !key.1.is_empty() {
            threads.insert(key.1.clone());
            continue;
        }
        let project = composer.project.as_ref().and_then(|project| {
            let title = project.str("title").unwrap_or_default();
            Some((project.str("id")?.to_owned(), title.to_owned()))
        });
        new.push(NewDraft {
            environment: key.0.clone(),
            project,
            preview: text.trim().lines().next().unwrap_or_default().to_owned(),
            attachments: draft.attachments.len(),
        });
    }
    new.sort_by(|a, b| a.environment.cmp(&b.environment));
    (threads, new)
}

/// The provider instance that an unsent thread of `environment` is set to, while nothing was
/// written for it; `None` once something was.
pub fn untouched_new_thread(environment: &str, cx: &App) -> Option<Option<String>> {
    let is_new = |key: &Key| key.1.is_empty() && (key.0.is_empty() || key.0 == environment);
    let closed = cx.try_global::<Closed>();
    if closed.is_some_and(|held| held.0.keys().any(|(key, _)| is_new(key))) {
        return None;
    }
    let mut instance = None;
    let held = cx.try_global::<Composers>().into_iter();
    for ((_, key), composer) in held.flat_map(|held| &held.0) {
        if !is_new(key) {
            continue;
        }
        let composer = composer.read(cx);
        if let Some(draft) = composer.drafts.get(&BoxId::Thread)
            && (!draft.text(cx).trim().is_empty() || !draft.attachments.is_empty())
        {
            return None;
        }
        let selection = composer.selection(cx);
        instance = selection.and_then(|it| it["instanceId"].as_str().map(str::to_owned));
    }
    Some(instance)
}

/// Empties the new thread's message of one environment.
pub fn discard_new(environment: &str, window: &mut Window, cx: &mut App) {
    discard(environment, "", window, cx);
}

/// Empties what is written and not sent for a thread.
pub fn discard(environment: &str, thread: &str, window: &mut Window, cx: &mut App) {
    let _ = discard_with_undo(environment, thread, window, cx);
}

/// What a draft held when the sidebar discarded it, until Undo puts it back.
pub struct DiscardedDraft {
    environment: String,
    thread: String,
    text: SharedString,
    attachments: Vec<DraftAttachment>,
    contexts: Vec<Value>,
    fresh_session: bool,
    reply_to: Option<Value>,
}

impl DiscardedDraft {
    fn key(&self) -> Key {
        (self.environment.clone(), self.thread.clone())
    }
}

fn composer_at(window_id: WindowId, key: &Key, cx: &App) -> Option<Entity<Composer>> {
    let held = cx.try_global::<Composers>()?;
    held.0.get(&(window_id, key.clone())).cloned()
}

fn has_new_content(composer: &Composer, cx: &App) -> bool {
    composer.drafts.get(&BoxId::Thread).is_some_and(|draft| {
        !draft.text(cx).trim().is_empty()
            || !draft.has_no_files()
            || !draft.contexts.is_empty()
            || draft.fresh_session
            || draft.reply_to.is_some()
            || draft.sending.is_some()
    })
}

/// Empties what is written and not sent for a thread, keeping it to put back on Undo.
pub fn discard_with_undo(
    environment: &str,
    thread: &str,
    window: &mut Window,
    cx: &mut App,
) -> Option<DiscardedDraft> {
    let key = (environment.to_owned(), thread.to_owned());
    let id = (window.window_handle().window_id(), key.clone());
    let composer = composer_at(id.0, &key, cx)?;
    composer.update(cx, |composer, cx| {
        let draft = composer.drafts.get_mut(&BoxId::Thread)?;
        let discarded = DiscardedDraft {
            environment: key.0.clone(),
            thread: key.1.clone(),
            text: draft.text(cx),
            attachments: std::mem::take(&mut draft.attachments),
            contexts: std::mem::take(&mut draft.contexts),
            fresh_session: std::mem::take(&mut draft.fresh_session),
            reply_to: draft.reply_to.take(),
        };
        draft.set_text("", window, cx);
        cx.notify();
        Some(discarded)
    })
}

/// Whether a discarded draft can be put back, rather than replacing a newer message.
pub fn can_restore_discarded(
    discarded: &DiscardedDraft,
    window: AnyWindowHandle,
    cx: &App,
) -> bool {
    let key = discarded.key();
    composer_at(window.window_id(), &key, cx)
        .is_some_and(|composer| !has_new_content(composer.read(cx), cx))
}

/// Puts a discarded draft back into its box.
#[allow(clippy::result_large_err)]
pub fn apply_discarded(
    discarded: DiscardedDraft,
    window: &mut Window,
    cx: &mut App,
) -> Result<(), DiscardedDraft> {
    let key = discarded.key();
    let Some(composer) = composer_at(window.window_handle().window_id(), &key, cx) else {
        return Err(discarded);
    };
    if has_new_content(composer.read(cx), cx) {
        return Err(discarded);
    }
    let mut pending = Some(discarded);
    composer.update(cx, |composer, cx| {
        let Some(discarded) = pending.take() else {
            return;
        };
        if !composer.drafts.contains_key(&BoxId::Thread) {
            pending = Some(discarded);
            return;
        }
        if let Some(draft) = composer.drafts.get_mut(&BoxId::Thread) {
            draft.attachments = discarded.attachments;
            draft.contexts = discarded.contexts;
            draft.fresh_session = discarded.fresh_session;
            draft.reply_to = discarded.reply_to;
            draft.set_text(discarded.text, window, cx);
        }
        composer.edited(&BoxId::Thread, window, cx);
    });
    match pending {
        None => Ok(()),
        Some(discarded) => Err(discarded),
    }
}

/// Files dropped on a thread's row, until the composer of that thread takes them.
#[derive(Default)]
struct Dropped(Option<(String, Vec<PathBuf>)>);

impl Global for Dropped {}

pub fn drop_on_thread(thread: &str, paths: Vec<PathBuf>, cx: &mut App) {
    cx.set_global(Dropped(Some((thread.to_owned(), paths))));
}

/// Links to what is written for `thread` and not sent, or for a new thread with `""`: the text
/// alone, and with the repository and the model.
pub fn prompt_links(thread: &str, window: &Window, cx: &App) -> (Option<String>, Option<String>) {
    let window = window.window_handle().window_id();
    let held = cx.try_global::<Composers>().into_iter();
    let mut composers = held
        .flat_map(|held| &held.0)
        .filter(|((owner, key), _)| *owner == window && key.1 == thread)
        .map(|(_, composer)| composer.read(cx));
    let written = composers.find_map(|composer| {
        let text = composer.drafts.get(&BoxId::Thread)?.text(cx);
        Some((composer, prompt_link(&text)?, text))
    });
    let Some((composer, plain, text)) = written else {
        return (None, None);
    };
    let project = composer.project.as_ref();
    let repository = project
        .and_then(|project| project.get("repositoryIdentity"))
        .and_then(prompt_link_repository);
    let with_context = repository.and_then(|repository| {
        let selection = composer.selection(cx);
        let config = composer.config(cx);
        let driver = selection.as_ref().and_then(|selection| {
            let mut providers = config.as_ref()?["providers"].as_array()?.iter();
            providers.find(|it| it["instanceId"] == selection["instanceId"])?["driver"].as_str()
        });
        let model = selection.as_ref().and_then(|it| it["model"].as_str());
        prompt_link_with_context(&text, &repository, driver, model)
    });
    (Some(plain), with_context)
}

/// Whether the message box of the context's thread still holds `text`.
pub fn box_holds(context: &ThreadContext, text: &str, cx: &App) -> bool {
    let id = |id: Option<&str>| id.unwrap_or_default().to_owned();
    let key = (id(context.environment_id()), id(context.thread_id()));
    let Some(held) = cx.try_global::<Composers>() else {
        return false;
    };
    let mut composers = held.0.iter().filter(|((_, held), _)| *held == key);
    composers.any(|(_, composer)| {
        let draft = composer.read(cx).drafts.get(&BoxId::Thread);
        draft.is_some_and(|draft| draft.input.read(cx).value().contains(text))
    })
}

/// The composer of the thread that `context` shows, made when there is none yet.
pub fn for_context(
    context: &Entity<ThreadContext>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Composer> {
    let shown = context.read(cx);
    let text = |id: Option<&str>| id.unwrap_or_default().to_owned();
    let key = (text(shown.environment_id()), text(shown.thread_id()));
    let id = (window.window_handle().window_id(), key.clone());
    let mut held = std::mem::take(&mut cx.default_global::<Composers>().0);
    held.retain(|_, composer| !composer.read(cx).is_disposable(cx));
    let composer = held
        .remove(&id)
        .unwrap_or_else(|| cx.new(|cx| Composer::new(key, window, cx)));
    held.insert(id, composer.clone());
    cx.set_global(Composers(held));
    composer.update(cx, |composer, cx| {
        composer.attach(context, window, cx);
        composer.take_dropped(window, cx);
    });
    composer
}

pub struct Composer {
    key: Key,
    window: AnyWindowHandle,
    context: WeakEntity<ThreadContext>,
    attached: Vec<Subscription>,
    pub seen: Option<Arc<ThreadState>>,
    pub shell: Option<Arc<ShellState>>,
    pub info: Arc<ThreadInfo>,
    /// The thread's project, or the one chosen for a new thread.
    pub project: Option<Row>,
    pub drafts: HashMap<BoxId, Draft>,
    pub next_attachment: u64,
    /// The id a new thread gets, kept when its message has to be sent again.
    pub new_thread_id: Option<String>,
    /// Set for a send after which a new thread opens (`composer.sendAndNewThread`).
    pub then_new: bool,
    /// The run that is being stopped.
    pub stopping: Option<String>,
    /// One side chat starts at a time.
    pub(super) starting_side_chat: bool,
    pub picks: Picks,
    /// The machine and the project of picks that came back with an unsent message, until the
    /// page shows them.
    picks_from: Option<(Option<String>, Option<String>)>,
    /// The environment the new thread's picks were made on.
    machine: Option<String>,
    /// The project, branch and folder of a new thread, as its page had them last.
    place: Option<NewThread>,
    /// Messages to a model whose thread may have started although no answer said so.
    pub(super) uncertain: HashSet<String>,
    /// The agent profiles of the server, watched once a new thread is on screen.
    pub(super) profiles: Profiles,
    pub popup: Option<Popup>,
    /// The pictures of a sent message while the large view shows them.
    pub viewed: Vec<DraftAttachment>,
    pub(super) suggestion: Suggestion,
    /// The list that a click outside it closed, and when.
    pub closed_popup: Option<(PopupKind, Instant)>,
    pub menu: Menu,
    pub requests: Requests,
    pub queue: Queue,
    /// Where the thread works, drawn under the box.
    pub strip: Option<Entity<BranchBar>>,
    pub banners: Banners,
    pub recalled: Option<Recalled>,
    /// "Edit from here" under way, and what it could not do until a page has shown that.
    pub(in crate::screens::thread) rewind: Option<Rewinding>,
    pub(in crate::screens::thread) rewind_problem: Option<String>,
    _rewind: Subscription,
    /// The pending debounced draft save, dropped when another edit restarts the wait.
    draft_save: Option<Task<()>>,
    _stash: Subscription,
    _dropped: Subscription,
    pub voice: Voice,
}

/// The stash is one list for every thread.
fn stash_changes(window: &mut Window, cx: &mut Context<Composer>) -> Subscription {
    stash::ensure(cx);
    cx.observe_global_in::<stash::Stash>(window, |_, _, cx| cx.notify())
}

impl Composer {
    fn new(key: Key, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            key,
            window: window.window_handle(),
            context: WeakEntity::new_invalid(),
            attached: Vec::new(),
            seen: None,
            shell: None,
            info: Arc::default(),
            project: None,
            drafts: HashMap::new(),
            next_attachment: 0,
            new_thread_id: None,
            then_new: false,
            stopping: None,
            starting_side_chat: false,
            picks: Picks::default(),
            picks_from: None,
            machine: None,
            place: None,
            uncertain: HashSet::new(),
            profiles: Profiles::default(),
            popup: None,
            viewed: Vec::new(),
            suggestion: Suggestion::default(),
            closed_popup: None,
            menu: Menu::default(),
            requests: Requests::default(),
            queue: Queue::default(),
            strip: None,
            banners: Banners::default(),
            recalled: None,
            rewind: None,
            rewind_problem: None,
            _rewind: cx.observe_global::<Live>(Self::follow_open_rewind),
            draft_save: None,
            _stash: stash_changes(window, cx),
            _dropped: cx.observe_global_in::<Dropped>(window, Self::take_dropped),
            voice: Voice::default(),
        };
        this.draft(&BoxId::Thread, window, cx);
        this
    }

    fn take_dropped(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dropped = cx.try_global::<Dropped>().and_then(|held| held.0.as_ref());
        let own = dropped.is_some_and(|(thread, _)| Some(thread.as_str()) == self.thread_id());
        if !own || self.context.upgrade().is_none() {
            return;
        }
        if let Some((_, paths)) = cx.default_global::<Dropped>().0.take() {
            self.drop_files(&paths, window, cx);
        }
    }

    /// A composer without a page, for the tests and the pictures.
    #[cfg(any(test, feature = "shots"))]
    pub fn recorded(thread_id: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new((String::new(), thread_id.to_owned()), window, cx)
    }

    /// Follows the page that shows this thread now.
    fn attach(
        &mut self,
        context: &Entity<ThreadContext>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context == context.downgrade() {
            return;
        }
        self.context = context.downgrade();
        // The one under the box still chose the branch and folder of the page before.
        self.strip = None;
        self.attached = vec![
            cx.observe_in(context, window, |this, _, window, cx| {
                this.follow(window, cx);
            }),
            cx.subscribe_in(context, window, |this, _, event, window, cx| match event {
                ThreadEvent::InsertText(text) => {
                    this.insert(text, window, cx);
                    this.focus(window, cx);
                }
                ThreadEvent::RemoveText(text) => this.remove_text(text, window, cx),
                ThreadEvent::Hand { prompt, contexts } => {
                    this.hand(prompt, contexts, window, cx);
                    this.focus(window, cx);
                }
                ThreadEvent::Command(command) => this.run_command(command, window, cx),
                _ => {}
            }),
            cx.observe_global::<super::profile::AskedProfile>(Self::take_asked_profile),
        ];
        self.follow(window, cx);
        self.focus(window, cx);
    }

    /// Reads the thread and the lists around it again, each only after it changed.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(model) = self
            .thread_id()
            .map(str::to_owned)
            .and_then(|thread| seeded_model(&thread, cx))
        {
            self.picks.model = Some(model);
        }
        let state = self.context.upgrade().and_then(|context| {
            let context = context.read(cx);
            context.timeline().map(|timeline| timeline.state())
        });
        self.follow_machine(cx);
        let shell = Live::get(cx).and_then(Live::shell);
        self.read(state, shell, window, cx);
        self.follow_project(cx);
        self.take_asked_profile(cx);
    }

    /// The model, the profiles and the thread id of a new thread belong to one machine.
    fn follow_machine(&mut self, cx: &mut App) {
        let data = Live::get(cx).and_then(Live::data);
        let active = data.and_then(|data| data.active_id());
        if self.thread_id().is_some() || active == self.machine {
            return;
        }
        if self.machine.is_some() {
            self.picks = Picks::default();
            self.profiles = Profiles::default();
            // The message for the other machine is given up.
            if let Some(id) = self.new_thread_id.take() {
                draft_id::release(&id, cx);
            }
            self.project = None;
        }
        self.machine = active;
        let from = self.picks_from.as_ref();
        if from.is_some_and(|(machine, _)| *machine != self.machine) {
            self.picks_from = None;
            self.picks = Picks::default();
        }
    }

    /// A new thread is about one project, which the branch bar and the header can change too.
    pub(super) fn follow_project(&mut self, cx: &mut Context<Self>) {
        if self.thread_id().is_some() {
            return;
        }
        let context = self.context.upgrade();
        let place = context.map(|context| context.read(cx).new_thread().clone());
        let asked = place.as_ref().and_then(|place| place.project_id.clone());
        self.place = place.or(self.place.take());
        let Some(asked) = asked else {
            return;
        };
        if self.project.as_ref().map(Row::id) == Some(asked.as_str()) {
            return;
        }
        if let Some(project) = self
            .projects()
            .iter()
            .find(|row| row.id() == asked)
            .cloned()
        {
            self.project = Some(project);
            let from = self.picks_from.take().and_then(|(_, project)| project);
            if from.as_ref() != Some(&asked) {
                self.picks = Default::default();
            }
            cx.notify();
        }
    }

    pub(super) fn start_picks_over(&mut self) {
        self.picks_from = None;
        self.picks = Picks::default();
    }

    /// Tells the rest of the page which project was picked here. Its folder and branch start
    /// over.
    pub fn tell_project(&self, cx: &mut Context<Self>) {
        let (Some(context), Some(project)) = (self.context.upgrade(), &self.project) else {
            return;
        };
        let next = NewThread {
            project_id: Some(project.id().to_owned()),
            ..NewThread::default()
        };
        context.update(cx, |context, cx| context.set_new_thread(next, cx));
    }

    pub fn read(
        &mut self,
        state: Option<Arc<ThreadState>>,
        shell: Option<Arc<ShellState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        fn same<T>(held: Option<&Arc<T>>, next: Option<&Arc<T>>) -> bool {
            match (held, next) {
                (Some(held), Some(next)) => Arc::ptr_eq(held, next),
                (None, None) => true,
                _ => false,
            }
        }
        let same_thread = same(self.seen.as_ref(), state.as_ref());
        if !same_thread
            && let Some(state) = &state
            && let Some(projection) = &state.projection
        {
            self.info = Arc::new(ThreadInfo::read(projection, state.history.has_more));
            self.banners.read(projection);
        }
        if !same_thread || !same(self.shell.as_ref(), shell.as_ref()) {
            self.seen = state;
            self.shell = shell;
            self.project = self.find_project();
            self.follow_children(cx);
        }
        self.read_children();
        self.settle_picks();
        if self.stopping.is_some() && self.stopping != self.info.active_run {
            self.stopping = None;
        }
        self.settle_requests(window, cx);
        self.settle_edit(window, cx);
        self.follow_banners(cx);
        self.follow_suggestion(cx);
        cx.notify();
    }

    fn find_project(&self) -> Option<Row> {
        let snapshot = self.shell.as_ref()?.snapshot.as_ref()?;
        let find = |id: &str| {
            let mut projects = snapshot.projects.iter();
            projects.find(|project| project.id() == id).cloned()
        };
        if self.thread_id().is_some() {
            return find(&self.info.project_id);
        }
        // A new thread starts in the project last worked in, as in the web app.
        let latest = || {
            let mut threads: Vec<&Row> = snapshot.threads.iter().collect();
            threads.sort_by_key(|thread| std::cmp::Reverse(thread.str("updatedAt")));
            threads
                .into_iter()
                .find_map(|thread| find(thread.str("projectId")?))
        };
        let chosen = self.project.as_ref();
        chosen
            .and_then(|project| find(project.id()))
            .or_else(latest)
            .or_else(|| snapshot.projects.first().cloned())
    }

    pub fn projects(&self) -> &[Row] {
        let snapshot = self
            .shell
            .as_ref()
            .and_then(|shell| shell.snapshot.as_ref());
        snapshot.map_or(&[], |snapshot| &snapshot.projects)
    }

    fn is_disposable(&self, cx: &App) -> bool {
        self.context.upgrade().is_none()
            && self.voice.is_idle()
            && self.queue.editing.is_none()
            && self.rewind.is_none()
            && self.drafts.values().all(|draft| draft.is_disposable(cx))
    }

    /// `None` for a new thread.
    pub fn thread_id(&self) -> Option<&str> {
        Some(&*self.key.1).filter(|id| !id.is_empty())
    }

    pub fn environment_id(&self) -> &str {
        &self.key.0
    }

    pub fn window_handle(&self) -> AnyWindowHandle {
        self.window
    }

    pub fn context(&self) -> Option<Entity<ThreadContext>> {
        self.context.upgrade()
    }

    pub fn is_loading(&self) -> bool {
        self.thread_id().is_some() && !self.info.is_loaded()
    }

    /// Where the agent works, for file searches.
    pub fn cwd(&self) -> Option<String> {
        let root = || {
            self.project
                .as_ref()?
                .str("workspaceRoot")
                .map(str::to_owned)
        };
        self.info.worktree_path.clone().or_else(root)
    }

    pub fn repository(&self) -> Option<String> {
        repository_selector(self.project.as_ref()?.get("repositoryIdentity")?)
    }

    pub fn config(&self, cx: &App) -> Option<Arc<Value>> {
        Live::get(cx)?.server_config()
    }

    pub fn is_connected(&self, cx: &App) -> bool {
        Live::get(cx).and_then(Live::connection) == Some(ConnectionStatus::Connected)
    }

    /// Whether this connection may change threads. The server decides in the end.
    pub fn can_operate(&self, cx: &App) -> bool {
        let data = Live::get(cx).and_then(Live::data);
        let environment = data.and_then(|data| data.environment(None).ok());
        match environment.map(|environment| environment.permission_status()) {
            Some(PermissionStatus::Granted(scopes)) => {
                scopes.iter().any(|scope| scope == ORCHESTRATION_OPERATE)
            }
            _ => true,
        }
    }

    pub fn follow_up(&self, cx: &App) -> ActiveTurnComposerAction {
        match preference(cx, "followUpBehavior").and_then(Value::as_str) {
            Some("queue") => ActiveTurnComposerAction::Queue,
            _ => ActiveTurnComposerAction::Steer,
        }
    }

    pub fn active_box(&self) -> BoxId {
        if let Some(open) = self.open_question() {
            return open.id;
        }
        if self.queue.editing.is_some() {
            return BoxId::Queued;
        }
        BoxId::Thread
    }

    /// The draft of a box, made when it has none.
    pub fn draft(&mut self, id: &BoxId, window: &mut Window, cx: &mut Context<Self>) -> &mut Draft {
        self.drafts.entry(id.clone()).or_insert_with(|| {
            let closed = cx.default_global::<Closed>();
            let typed_before = closed.0.remove(&(self.key.clone(), id.clone()));
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 12)
                    .placeholder(copy::PLACEHOLDER)
            });
            let typed = {
                let id = id.clone();
                cx.subscribe_in(&input, window, move |this, _, event, window, cx| {
                    this.box_changed(&id, event, window, cx);
                })
            };
            let mut draft = Draft {
                input,
                attachments: Vec::new(),
                preparing: Vec::new(),
                held_send: None,
                sending: None,
                contexts: Vec::new(),
                fresh_session: false,
                reply_to: None,
                notice: None,
                _typed: typed,
            };
            if let Some(before) = typed_before {
                draft
                    .input
                    .update(cx, |input, cx| input.set_value(before.text, window, cx));
                draft.attachments = before.attachments;
                draft.contexts = before.contexts;
                draft.fresh_session = before.fresh_session;
                draft.reply_to = before.reply_to;
                if before.new_thread_id.is_some() {
                    self.new_thread_id = before.new_thread_id;
                }
                self.next_attachment = self.next_attachment.max(before.next_attachment);
                if *id == BoxId::Thread
                    && (self.machine.is_none() || self.machine == before.machine)
                {
                    self.picks = before.picks;
                    // The server was asked for the mode of a thread when it was picked.
                    if !self.key.1.is_empty() {
                        self.picks.runtime_mode = None;
                    }
                    let project = before.place.and_then(|place| place.project_id);
                    self.picks_from = Some((before.machine, project));
                }
            }
            draft
        })
    }

    pub fn active_draft(&self) -> Option<&Draft> {
        self.drafts.get(&self.active_box())
    }

    fn box_changed(
        &mut self,
        id: &BoxId,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.requests.typed(now_ms());
                self.edited(id, window, cx);
            }
            InputEvent::Focus | InputEvent::Blur => {
                self.requests.focus(matches!(event, InputEvent::Focus));
                self.track_menu(window, cx);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {}
        }
    }

    /// After the text of a box changed by any means.
    pub fn edited(&mut self, id: &BoxId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = self.drafts.get_mut(id) {
            draft.held_send = None;
            draft.notice.take_if(|notice| !notice.is_error);
        }
        self.answer_edited(id, cx);
        self.show_chips(id, cx);
        self.track_menu(window, cx);
        self.settle_requests(window, cx);
        if *id == BoxId::Thread {
            self.save_draft_soon(cx);
        }
        cx.notify();
    }

    /// Writes the drafts after typing pauses, off the UI thread.
    fn save_draft_soon(&mut self, cx: &mut Context<Self>) {
        if cx.try_global::<DraftFile>().is_none() {
            return;
        }
        self.draft_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DRAFT_SAVE_AFTER).await;
            let Some(snapshot) = cx.update(|cx| take_draft_snapshot(cx)) else {
                return;
            };
            let saved = cx
                .background_spawn(async move { write_snapshot(snapshot) })
                .await
                .map_err(|error| error.to_string());
            let _ = this.update(cx, |this, cx| this.draft_save_finished(saved, cx));
        }));
    }

    fn draft_save_finished(&mut self, saved: Result<(), String>, cx: &mut Context<Self>) {
        let failed = saved.is_err();
        if let Err(error) = &saved {
            eprintln!("Could not keep the message drafts: {error}");
        }
        let was_failing = cx.default_global::<DraftSaveFailure>().0;
        cx.default_global::<DraftSaveFailure>().0 = failed;
        let Some(draft) = self.drafts.get_mut(&BoxId::Thread) else {
            return;
        };
        if failed && !was_failing {
            draft.notice =
                Some(Notice::error(copy::DRAFT_NOT_SAVED).detail(copy::DRAFT_NOT_SAVED_DETAIL));
            cx.notify();
        } else if !failed
            && draft
                .notice
                .as_ref()
                .is_some_and(|notice| notice.title.as_str() == copy::DRAFT_NOT_SAVED)
        {
            draft.notice = None;
            cx.notify();
        }
    }

    pub(super) fn run_command(
        &mut self,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            "thread.stop" => self.stop(window, cx),
            "side_chat.open" => self.open_side_chat(window, cx),
            "composer.increaseEffort" => self.step_effort(true, window, cx),
            "composer.decreaseEffort" => self.step_effort(false, window, cx),
            "composer.effort" => self.open_effort(window, cx),
            "modelPicker.toggle" if self.popup_is(&PopupKind::Models) => {
                self.close_popup(window, cx);
            }
            "modelPicker.toggle" => self.open_models(window, cx),
            "composer.dictation" => self.toggle_voice(cx),
            "composer.focus" => {
                let id = self.active_box();
                let input = self.draft(&id, window, cx).input.clone();
                input.update(cx, |input, cx| input.focus(window, cx));
            }
            _ => {}
        }
    }

    pub fn is_typing(&self, window: &Window, cx: &App) -> bool {
        let input = self
            .active_draft()
            .map(|draft| draft.input.focus_handle(cx));
        input.is_some_and(|focus| focus.is_focused(window))
    }

    /// Adds a question and its records to the thread's box, as `writeHandoffToComposer` does.
    fn hand(
        &mut self,
        prompt: &str,
        contexts: &[Value],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = self.draft(&BoxId::Thread, window, cx);
        let before = draft.text(cx);
        replace_records(&mut draft.contexts, contexts);
        let text = handed_text(&before, prompt, contexts);
        draft.set_text(text, window, cx);
    }

    /// Writes over the selection of the box on screen.
    pub fn insert(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_box();
        let draft = self.draft(&id, window, cx);
        let range = draft.input.read(cx).selected_range();
        let caret = range.start + text.len();
        draft.replace(range, text, caret, window, cx);
        self.edited(&id, window, cx);
    }

    fn remove_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let id = BoxId::Thread;
        let draft = self.draft(&id, window, cx);
        let start = draft.input.read(cx).value().find(text);
        if let Some(start) = start {
            draft.replace(start..start + text.len(), "", start, window, cx);
            self.edited(&id, window, cx);
        }
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_box();
        let input = self.draft(&id, window, cx).input.clone();
        input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Shows a notice on the box that is on screen.
    pub fn report(&mut self, notice: Notice, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_box();
        self.draft(&id, window, cx).notice = Some(notice);
        cx.notify();
    }

    /// Runs `then` with the composer's window, for answers that come back without one.
    pub fn in_window(
        &self,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let (window, this) = (self.window, cx.entity());
        cx.defer(move |cx| {
            // The window can be closed by now, and then nobody waits for the answer.
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| then(this, window, cx));
            });
        });
    }
}

/// A `ClientSettings` value; `None` while the user kept the default.
pub fn preference<'a>(cx: &'a App, key: &str) -> Option<&'a Value> {
    Live::get(cx)?.preferences().values().get(key)
}

pub fn now_ms() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as i64)
}

/// One part of the page, drawn from the composer it shares with the others.
pub struct Part {
    composer: Entity<Composer>,
    draw: Draw,
    _composer: Subscription,
}

pub type Draw = fn(&mut Composer, &mut Window, &mut Context<Composer>) -> AnyElement;

impl Part {
    pub fn view(
        context: &Entity<ThreadContext>,
        draw: Draw,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyView {
        let composer = for_context(context, window, cx);
        Self::of(composer, draw, cx)
    }

    pub fn of(composer: Entity<Composer>, draw: Draw, cx: &mut App) -> AnyView {
        cx.new(|cx| Self {
            _composer: cx.observe(&composer, |_, _, cx| cx.notify()),
            composer,
            draw,
        })
        .into()
    }
}

impl Render for Part {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let draw = self.draw;
        self.composer
            .update(cx, |composer, cx| draw(composer, window, cx))
    }
}
