//! The message box below the open thread, from `apps/web/src/components/chat/ChatComposer.tsx`.

mod attachments;
mod backend;
mod child_approvals;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod child_approvals_tests;
mod commands;
mod draft;
mod draw;
mod editor;
mod history;
mod intake;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod live_tests;
mod menu;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod menu_tests;
mod queue;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod queue_tests;
mod queue_view;
mod requests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod requests_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
mod thread_info;

use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use eframe::egui::{Context, Galley, Id, TextureHandle, Ui, ViewportCommand};
use ortres_client::composer_dispatch::{
    ActiveTurnComposerAction, ComposerDispatchMode, is_clear_composer_command,
    is_usage_limits_command, parse_side_chat_command, resolve_composer_dispatch_mode,
};
use ortres_client::composer_list_continuation::{
    ComposerListEdit, list_continuation_for_enter, list_indent_for_tab, list_outdent_for_tab,
};
use ortres_client::composer_pull_requests::repository_selector;
use ortres_client::store::{OpenThread, Row, ThreadState};
use ortres_client::thread_commands::StopTurn;
use ortres_client::thread_title::derive_thread_title_seed;
use ortres_shared::composer_context_references::{
    ATTACHMENT_ONLY_BOOTSTRAP_PROMPT, composer_context_references_to_labels,
};
use ortres_shared::js_text::{en_us_integer, js_trim};
use serde_json::Value;

use self::attachments::{MAX_FILE_BYTES, Source};
use self::backend::{Backend, DraftKey, Mailbox, Reply, Submission, not_connected, send_failure};
use self::child_approvals::Children;
use self::draft::{Draft, Notice};
use self::editor::{EventRouter, KeyAction, Situation};
use self::history::Recalled;
use self::menu::Menu;
use self::queue::{Editing, QueueView};
use self::requests::Requests;
use self::thread_info::ThreadInfo;
use super::{Action, ViewContext};
use crate::i18n::msg;
use crate::shortcuts::Shortcuts;
use crate::unported::Screen;
use crate::views::settings::{FOLLOW_UP_BEHAVIOR, SEND_SHORTCUT};
use crate::views::sidebar::children_asking_approval;

/// `PROVIDER_SEND_TURN_MAX_INPUT_CHARS`, in UTF-16 units.
const MAX_INPUT_CHARS: usize = 120_000;
/// `STOP_PENDING_MAX_MS`
const STOP_PENDING_SECONDS: f64 = 10.0;

/// A stop the server has not carried out yet.
struct Stopping {
    key: DraftKey,
    run_id: String,
    since: f64,
}

/// The thread on screen.
#[derive(Default)]
struct Opened {
    key: DraftKey,
    thread: Option<OpenThread>,
    seen: Option<Arc<ThreadState>>,
    info: Arc<ThreadInfo>,
    cwd: Option<String>,
    repository: Option<String>,
    /// The shell's lists `cwd` came from.
    projects: Option<Arc<Vec<Row>>>,
    children: Children,
    /// The shell's list `children` came from.
    threads: Option<Arc<Vec<Row>>>,
}

/// `ClientSettings["sendShortcut"]`.
#[derive(Clone, Copy)]
enum SendShortcut {
    Enter,
    ModEnterMultiline,
    ModEnter,
}

pub struct Composer {
    drafts: HashMap<DraftKey, Draft>,
    opened: Option<Opened>,
    router: EventRouter,
    menu: Menu,
    stopping: Option<Stopping>,
    /// When Ctrl+Shift+V asked for a paste that stays inline.
    paste_inline: Option<f64>,
    next_attachment: u64,
    sender: mpsc::Sender<Reply>,
    replies: mpsc::Receiver<Reply>,
    /// Images decode one at a time: each may take hundreds of megabytes.
    decoding: Arc<std::sync::Mutex<()>>,
    /// The thumbnails on screen, by attachment; they belong to the open window.
    textures: HashMap<u64, TextureHandle>,
    send_shortcut: SendShortcut,
    follow_up: ActiveTurnComposerAction,
    /// The queued message being rewritten, by thread; it survives going to another one.
    editing: HashMap<DraftKey, Editing>,
    /// The queued message a request is out for.
    busy_run: Option<String>,
    queue_view: QueueView,
    requests: Requests,
    recalled: Option<Recalled>,
    /// The text as last laid out, to see which line the caret is on.
    galley: Option<Arc<Galley>>,
    shortcuts: Shortcuts,
    /// Puts the caret back into the box after a click elsewhere.
    focus_box: bool,
    height: f32,
}

impl Default for Composer {
    fn default() -> Self {
        let (sender, replies) = mpsc::channel();
        Self {
            drafts: HashMap::new(),
            opened: None,
            router: EventRouter::default(),
            menu: Menu::default(),
            stopping: None,
            paste_inline: None,
            next_attachment: 0,
            sender,
            replies,
            decoding: Arc::default(),
            textures: HashMap::new(),
            send_shortcut: SendShortcut::Enter,
            follow_up: ActiveTurnComposerAction::Steer,
            editing: HashMap::new(),
            busy_run: None,
            queue_view: QueueView::default(),
            requests: Requests::default(),
            recalled: None,
            galley: None,
            shortcuts: Shortcuts::default(),
            focus_box: false,
            height: 0.0,
        }
    }
}

fn still_sending() -> Notice {
    Notice::info("Still sending your previous message.")
        .then("Send again once it goes through or fails.")
}

fn editor_id(key: &DraftKey) -> Id {
    Id::unique(("composer", &key.0, &key.1))
}

fn now_ms() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as i64)
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `getComposerPromptLengthValidationMessage`
fn length_notice(prompt: &str) -> Option<Notice> {
    let excess = utf16_len(prompt).checked_sub(MAX_INPUT_CHARS + 1)? + 1;
    let message = if excess == 1 {
        "Prompt is {excess} character over the {limit}-character limit. Shorten or split it before sending."
    } else {
        "Prompt is {excess} characters over the {limit}-character limit. Shorten or split it before sending."
    };
    Some(
        Notice::error(message)
            .var("excess", en_us_integer(excess as u64))
            .var("limit", en_us_integer(MAX_INPUT_CHARS as u64)),
    )
}

fn capability<'a>(config: Option<&'a Value>, name: &str) -> Option<&'a Value> {
    config?.get("environment")?.get("capabilities")?.get(name)
}

/// `fileAttachmentStagingLimit`
fn file_limit(config: Option<&Value>) -> Option<u64> {
    let limit = capability(config, "fileAttachments")?
        .get("maxUploadBytes")?
        .as_u64()?;
    Some(limit.min(MAX_FILE_BYTES))
}

impl Composer {
    /// Stops following the child threads once the thread is no longer the screen.
    pub fn leave_thread(&mut self) {
        if let Some(opened) = &mut self.opened {
            opened.children = Children::default();
            opened.threads = None;
        }
    }

    /// Frees what belongs to a window that is closing; drafts stay.
    pub fn detach(&mut self) {
        self.leave_thread();
        self.textures.clear();
    }

    pub fn show(&mut self, ui: &mut Ui, cx: &ViewContext<'_>) -> Option<Action> {
        let Screen::Thread {
            environment_id,
            thread_id,
        } = cx.screen
        else {
            return None;
        };
        let key = (environment_id.clone(), thread_id.clone());
        self.send_shortcut = match cx.preferences.choice(SEND_SHORTCUT) {
            "mod-enter" => SendShortcut::ModEnter,
            "mod-enter-multiline" => SendShortcut::ModEnterMultiline,
            _ => SendShortcut::Enter,
        };
        self.follow_up = match cx.preferences.choice(FOLLOW_UP_BEHAVIOR) {
            "queue" => ActiveTurnComposerAction::Queue,
            _ => ActiveTurnComposerAction::Steer,
        };
        self.open(ui, key);
        self.follow_thread(cx);
        self.follow_children(cx);
        let backend = cx.server.map(|server| server as &dyn Backend);
        self.show_open(ui, cx, backend);
        None
    }

    fn open(&mut self, ui: &Ui, key: DraftKey) {
        if self.opened.as_ref().is_some_and(|opened| opened.key == key) {
            return;
        }
        self.drafts.retain(|_, draft| !draft.is_disposable());
        self.router = EventRouter::default();
        self.menu.reset();
        self.paste_inline = None;
        self.recalled = None;
        self.queue_view = QueueView::default();
        self.opened = Some(Opened {
            key,
            ..Opened::default()
        });
        let id = editor_id(&self.active_key());
        ui.memory_mut(|memory| memory.request_focus(id));
    }

    /// Reads the thread again only after it changed.
    fn follow_thread(&mut self, cx: &ViewContext<'_>) {
        let (Some(opened), Some(server)) = (&mut self.opened, cx.server) else {
            return;
        };
        let thread = opened
            .thread
            .get_or_insert_with(|| server.store.open_thread(&opened.key.1));
        let state = thread.state();
        let projects = server
            .store
            .shell()
            .snapshot
            .as_ref()
            .map(|snapshot| Arc::clone(&snapshot.projects));
        let same_thread = opened
            .seen
            .as_ref()
            .is_some_and(|seen| Arc::ptr_eq(seen, &state));
        let same_projects = match (&opened.projects, &projects) {
            (Some(held), Some(projects)) => Arc::ptr_eq(held, projects),
            (None, None) => true,
            _ => false,
        };
        if same_thread && same_projects {
            return;
        }
        if let Some(projection) = &state.projection {
            opened.info = Arc::new(ThreadInfo::read(projection, state.history.has_more));
        }
        let project = projects.as_ref().and_then(|projects| {
            let mut projects = projects.iter();
            projects.find(|project| project.id() == opened.info.project_id)
        });
        let root = || project?.str("workspaceRoot").map(str::to_owned);
        opened.cwd = opened.info.worktree_path.clone().or_else(root);
        opened.repository = project
            .and_then(|project| project.get("repositoryIdentity"))
            .and_then(repository_selector);
        opened.seen = Some(state);
        opened.projects = projects;
    }

    /// Subscribes to the children that ask for approval, and to no others.
    fn follow_children(&mut self, cx: &ViewContext<'_>) {
        let (Some(opened), Some(server)) = (&mut self.opened, cx.server) else {
            return;
        };
        let shell = server.store.shell();
        let threads = shell.snapshot.as_ref().map(|snapshot| &snapshot.threads);
        if let Some(threads) = threads
            && !(opened.threads.as_ref()).is_some_and(|held| Arc::ptr_eq(held, threads))
        {
            let asking = children_asking_approval(threads, &opened.key.0, &opened.key.1);
            let open = |id: &str| Box::new(server.store.open_thread(id)) as _;
            opened.children.watch(&asking, open);
            opened.threads = Some(Arc::clone(threads));
        }
        opened.children.read();
    }

    fn mailbox(&self, ctx: &Context) -> Mailbox {
        Mailbox {
            sender: self.sender.clone(),
            ctx: ctx.clone(),
        }
    }

    fn show_open(&mut self, ui: &mut Ui, cx: &ViewContext<'_>, backend: Option<&dyn Backend>) {
        if self.opened.is_none() {
            return;
        }
        let ctx = ui.ctx().clone();
        self.shortcuts.read(backend.and_then(Backend::config));
        self.take_replies(&ctx, backend);
        self.settle_requests(&ctx, backend);
        self.settle_edit(&ctx);
        self.take_queue_shortcuts(&ctx, &self.active_key(), backend);
        let key = self.active_key();
        // A question without room for text takes no files either.
        let files_to = if self.box_is_disabled() {
            self.thread_key()
        } else {
            key.clone()
        };
        self.take_dropped_files(&ctx, &files_to, backend);
        self.handle_events(&ctx, cx, &key, backend);
        let now = ctx.input(|input| input.time);
        self.settle_stop(&ctx, now);
        self.draw(ui, cx, backend);
        self.track_menu(&ctx, cx, &self.active_key(), backend);
        if let Some(backend) = backend {
            let mailbox = self.mailbox(&ctx);
            self.menu.poll(backend, &mailbox, now, now_ms());
        }
    }

    fn info(&self) -> Arc<ThreadInfo> {
        self.opened
            .as_ref()
            .map(|opened| Arc::clone(&opened.info))
            .unwrap_or_default()
    }

    fn take_replies(&mut self, ctx: &Context, backend: Option<&dyn Backend>) {
        while let Ok(reply) = self.replies.try_recv() {
            let Some(reply) = self.menu.receive(reply, now_ms()) else {
                continue;
            };
            match reply {
                Reply::Sent { key, result } => {
                    let draft = self.drafts.entry(key.clone()).or_default();
                    match result {
                        Ok(()) => {
                            draft.sending = None;
                            draft.notice.take_if(|notice| !notice.is_error);
                        }
                        Err(error) => {
                            let compacting = draft
                                .sending
                                .as_ref()
                                .is_some_and(|outgoing| outgoing.is_compaction);
                            draft.restore_failed(if compacting {
                                Notice::error("Failed to compact context.").then(error.to_string())
                            } else {
                                send_failure(error)
                            });
                            editor::reset(ctx, editor_id(&key), &draft.text);
                        }
                    }
                }
                Reply::Prepared { key, id, result } => {
                    self.take_prepared(ctx, key, id, result, backend);
                }
                Reply::Stopped { key, result } => {
                    if let Err(error) = result {
                        self.stopping.take_if(|stopping| stopping.key == key);
                        self.drafts.entry(key).or_default().notice = Some(
                            Notice::error("Failed to interrupt the current turn.")
                                .then(error.to_string()),
                        );
                    }
                }
                Reply::Queued {
                    key,
                    run_id,
                    action,
                    result,
                } => self.take_queued(key, &run_id, &action, result),
                Reply::Edited { key, result } => self.take_edited(ctx, &key, result, backend),
                Reply::Responded {
                    key,
                    request_id,
                    kind,
                    result,
                } => self.take_response(ctx, &key, &request_id, kind, result),
                Reply::Declined { key, result } => self.take_declined(ctx, &key, result, backend),
                Reply::Found { .. }
                | Reply::Scanned { .. }
                | Reply::PullRequests { .. }
                | Reply::PullRequest { .. } => {}
            }
        }
    }

    /// Writes over the selection.
    fn insert(&mut self, ctx: &Context, key: &DraftKey, text: &str) {
        let draft = self.drafts.entry(key.clone()).or_default();
        let id = editor_id(key);
        let range = editor::selection(ctx, id, &draft.text);
        let caret = range.start + text.len();
        editor::replace(ctx, id, &mut draft.text, range, text, caret);
        self.edited(key);
    }

    /// After the text changed by any means.
    fn edited(&mut self, key: &DraftKey) {
        if let Some(draft) = self.drafts.get_mut(key) {
            draft.held_send = None;
            draft.notice.take_if(|notice| !notice.is_error);
        }
    }

    fn situation(
        &mut self,
        ctx: &Context,
        cx: &ViewContext<'_>,
        key: &DraftKey,
        backend: Option<&dyn Backend>,
    ) -> Situation {
        self.track_menu(ctx, cx, key, backend);
        Situation {
            menu_open: self.menu.is_open(),
            menu_has_items: self.menu.has_items(),
            in_list: self.list_edit(ctx, key, list_indent_for_tab).is_some(),
            requires_modifier: match self.send_shortcut {
                SendShortcut::Enter => false,
                SendShortcut::ModEnterMultiline => {
                    (self.drafts.get(key)).is_some_and(|draft| draft.text.contains(['\r', '\n']))
                }
                SendShortcut::ModEnter => true,
            },
            can_recall: self.can_recall(key),
        }
    }

    /// `None` when the caret is not in a list item, or text is selected.
    fn list_edit(
        &self,
        ctx: &Context,
        key: &DraftKey,
        edit: fn(&str, usize) -> Option<ComposerListEdit>,
    ) -> Option<ComposerListEdit> {
        let text = &self.drafts.get(key)?.text;
        let range = editor::selection(ctx, editor_id(key), text);
        range.is_empty().then(|| edit(text, range.start)).flatten()
    }

    fn apply_list_edit(&mut self, ctx: &Context, key: &DraftKey, edit: Option<ComposerListEdit>) {
        let (Some(edit), Some(draft)) = (edit, self.drafts.get_mut(key)) else {
            return;
        };
        editor::replace(
            ctx,
            editor_id(key),
            &mut draft.text,
            edit.start..edit.end,
            &edit.replacement,
            edit.cursor_after,
        );
        self.edited(key);
    }

    fn handle_events(
        &mut self,
        ctx: &Context,
        cx: &ViewContext<'_>,
        key: &DraftKey,
        backend: Option<&dyn Backend>,
    ) {
        let id = editor_id(key);
        if !ctx.memory(|memory| memory.has_focus(id)) {
            let stranded = self.router.take_stranded_text();
            if !stranded.is_empty() {
                self.insert(ctx, key, &stranded);
            }
            return;
        }
        ctx.input_mut(|input| self.router.begin(&mut input.events));
        loop {
            let situation = self.situation(ctx, cx, key, backend);
            let Some(action) = self.router.next_action(situation) else {
                break;
            };
            self.act(ctx, key, action, backend);
        }
        if ctx.input_mut(|input| self.router.finish(&mut input.events)) {
            ctx.request_repaint();
        }
    }

    fn act(
        &mut self,
        ctx: &Context,
        key: &DraftKey,
        action: KeyAction,
        backend: Option<&dyn Backend>,
    ) {
        match action {
            KeyAction::Send { alternate } => self.submit(ctx, key, alternate, backend),
            KeyAction::Newline => match self.list_edit(ctx, key, list_continuation_for_enter) {
                Some(edit) => self.apply_list_edit(ctx, key, Some(edit)),
                None => self.insert(ctx, key, "\n"),
            },
            KeyAction::Indent => {
                let edit = self.list_edit(ctx, key, list_indent_for_tab);
                self.apply_list_edit(ctx, key, edit);
            }
            KeyAction::Outdent => {
                let edit = self.list_edit(ctx, key, list_outdent_for_tab);
                self.apply_list_edit(ctx, key, edit);
            }
            KeyAction::MenuUp => self.menu.move_highlight(false),
            KeyAction::MenuDown => self.menu.move_highlight(true),
            KeyAction::MenuAccept => self.accept(ctx, key, backend),
            KeyAction::MenuDismiss => self.menu.dismiss(),
            KeyAction::History { backward } => self.recall(ctx, key, backward),
            KeyAction::RequestInlinePaste => {
                self.paste_inline = Some(ctx.input(|input| input.time));
                ctx.send_viewport_cmd(ViewportCommand::RequestPaste);
            }
            KeyAction::PasteText(text) => self.paste_text(ctx, key, text, backend),
            KeyAction::PasteImage(pixels) => {
                self.paste_inline = None;
                let source = ("image.png".to_owned(), Source::Pixels(pixels));
                self.attach(ctx, key, vec![source], backend);
            }
        }
    }

    fn dispatch_mode(&self, alternate: bool) -> ComposerDispatchMode {
        let info = self.info();
        // A message that declines what the turn waits for steers it instead of waiting too.
        let follow_up = if self.redirects_turn() {
            ActiveTurnComposerAction::Steer
        } else {
            self.follow_up
        };
        resolve_composer_dispatch_mode(
            info.running,
            alternate,
            Some(follow_up),
            Some(info.can_steer),
        )
    }

    /// Sends the draft, or says why not and leaves it as it is.
    fn submit(
        &mut self,
        ctx: &Context,
        key: &DraftKey,
        alternate: bool,
        backend: Option<&dyn Backend>,
    ) {
        if self.editing.values().any(|editing| editing.key == *key) {
            self.save_edit(ctx, key, alternate, backend);
            return;
        }
        if self.is_question(key) {
            self.advance_question(ctx, backend);
            return;
        }
        let config = backend.and_then(Backend::config);
        let can_start_fresh = self.can_start_fresh(config.as_deref());
        let mode = self.dispatch_mode(alternate);
        let mailbox = self.mailbox(ctx);
        let model_selection = self
            .opened
            .as_ref()
            .filter(|opened| opened.key == *key)
            .and_then(|opened| opened.info.model_selection.clone());
        let draft = self.drafts.entry(key.clone()).or_default();
        if draft.is_blank() {
            return;
        }
        let prompt = js_trim(&draft.text).to_owned();
        let only_text = draft.attachments.is_empty()
            && draft.preparing.is_empty()
            && draft.used_contexts().is_empty();
        if can_start_fresh && only_text && is_clear_composer_command(&prompt) {
            draft.text.clear();
            draft.fresh_session = true;
            draft.notice = None;
            editor::reset(ctx, editor_id(key), "");
            return;
        }
        let refusal = if draft.sending.is_some() {
            Some(still_sending())
        } else if parse_side_chat_command(&prompt).is_some() {
            Some(Notice::error("Side chat not started").then(MISSING_COMMAND))
        } else if is_usage_limits_command(&prompt) {
            Some(Notice::error(MISSING_COMMAND))
        } else {
            length_notice(&prompt)
        };
        if refusal.is_some() {
            draft.notice = refusal;
            return;
        }
        let (Some(backend), Some(model_selection)) = (
            backend.filter(|backend| backend.is_connected()),
            model_selection,
        ) else {
            draft.notice = Some(not_connected());
            return;
        };
        if !draft.preparing.is_empty() {
            draft.held_send = Some(alternate);
            return;
        }
        if !self.answer_approvals(ctx, key, alternate, backend) {
            return;
        }
        let draft = self.drafts.entry(key.clone()).or_default();
        let context = draft.used_contexts();
        let outgoing = draft.start_sending();
        editor::reset(ctx, editor_id(key), "");
        let fresh_context = outgoing.fresh_session && can_start_fresh;
        let names: Vec<(bool, &str)> = outgoing
            .attachments
            .iter()
            .map(|held| (held.is_image, held.name.as_str()))
            .collect();
        let title_seed =
            derive_thread_title_seed(&composer_context_references_to_labels(&prompt), &names);
        let submission = Submission {
            key: key.clone(),
            text: if prompt.is_empty() {
                ATTACHMENT_ONLY_BOOTSTRAP_PROMPT.to_owned()
            } else {
                prompt
            },
            attachments: outgoing.attachments,
            title_seed,
            model_selection,
            // A fresh session cannot take over the running turn.
            mode: match mode {
                ComposerDispatchMode::Steer | ComposerDispatchMode::Restart if fresh_context => {
                    ComposerDispatchMode::Queue
                }
                mode => mode,
            },
            context,
            fresh_context,
        };
        backend.send(submission, mailbox);
    }

    fn stop(&mut self, ctx: &Context, key: &DraftKey, backend: Option<&dyn Backend>) {
        let Some(run_id) = self.info().active_run.clone() else {
            return;
        };
        let Some(backend) = backend.filter(|backend| backend.is_connected()) else {
            self.drafts.entry(key.clone()).or_default().notice =
                Some(Notice::error("Failed to interrupt the current turn.").then("Not connected"));
            return;
        };
        let config = backend.config();
        let stop = if capability(config.as_deref(), "threadStop") == Some(&Value::Bool(true)) {
            StopTurn::Thread
        } else {
            StopTurn::Run(run_id.clone())
        };
        self.stopping = Some(Stopping {
            key: self.thread_key(),
            run_id,
            since: ctx.input(|input| input.time),
        });
        backend.stop(self.thread_key(), stop, self.mailbox(ctx));
    }

    /// Ends the wait once the run is over, or offers Stop again when it does not end.
    fn settle_stop(&mut self, ctx: &Context, now: f64) {
        let (Some(stopping), Some(opened)) = (&self.stopping, &self.opened) else {
            return;
        };
        if stopping.key != opened.key {
            return;
        }
        let left = stopping.since + STOP_PENDING_SECONDS - now;
        if opened.info.active_run.as_ref() != Some(&stopping.run_id) || left <= 0.0 {
            self.stopping = None;
        } else {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
        }
    }
}

/// The side chat and the usage limits have no view here yet.
const MISSING_COMMAND: &str = msg("This action is currently unavailable.");
