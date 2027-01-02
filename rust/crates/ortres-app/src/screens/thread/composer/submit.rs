//! What Enter, the round button and `/compact` do, from `useComposerSend.ts`.

use std::time::Duration;

use gpui_kit::*;
use ortres_client::composer_dispatch::{
    ActiveTurnComposerAction, ComposerDispatchMode, is_clear_composer_command,
    is_usage_limits_command, parse_side_chat_command, resolve_composer_dispatch_mode,
};
use ortres_client::provider_skills::find_provider;
use ortres_client::store::ThreadStatus;
use ortres_client::thread_commands::{StopTurn, uuid_v4};
use ortres_client::thread_title::derive_thread_title_seed;
use ortres_shared::composer_context_legacy::upgrade_legacy_context_message::format_composer_context_reference;
use ortres_shared::composer_context_references::{
    ATTACHMENT_ONLY_BOOTSTRAP_PROMPT, collect_composer_context_references,
    composer_context_references_to_labels,
};
use ortres_shared::js_text::{en_us_integer, js_trim};
use serde_json::{Value, json};

use super::super::draft_id;
use super::draft::{Notice, Outgoing, used_contexts};
use super::send::{Launch, Message, SendError, deliver, launch, not_connected};
use super::side::gate;
use super::state::{BoxId, Composer, checkout_of, keep_checkout};
use super::strings as copy;
use crate::live::commands::dispatch;
use crate::screens::pull_requests::detail::model::parse_change_request_url;

/// `PROVIDER_SEND_TURN_MAX_INPUT_CHARS`, in UTF-16 units.
pub const MAX_INPUT_CHARS: usize = 120_000;
/// `STOP_PENDING_MAX_MS`
const STOP_PENDING: Duration = Duration::from_secs(10);
const COMPACT: &str = "/compact";

pub fn capability<'a>(config: Option<&'a Value>, name: &str) -> Option<&'a Value> {
    config?.get("environment")?.get("capabilities")?.get(name)
}

/// `getComposerPromptLengthValidationMessage`
pub fn length_notice(prompt: &str) -> Option<Notice> {
    let length = prompt.encode_utf16().count();
    let excess = length.checked_sub(MAX_INPUT_CHARS + 1)? + 1;
    let noun = if excess == 1 {
        "character"
    } else {
        "characters"
    };
    Some(Notice::error(format!(
        "Prompt is {} {noun} over the {}-character limit. Shorten or split it before sending.",
        en_us_integer(excess as u64),
        en_us_integer(MAX_INPUT_CHARS as u64),
    )))
}

fn still_sending() -> Notice {
    Notice::info(copy::STILL_SENDING).detail(copy::SEND_AGAIN)
}

impl Composer {
    pub fn dispatch_mode(&self, alternate: bool, cx: &App) -> ComposerDispatchMode {
        // A message that declines what the turn waits for steers it instead of waiting too.
        let follow_up = if self.redirects_turn() {
            ActiveTurnComposerAction::Steer
        } else {
            self.follow_up(cx)
        };
        resolve_composer_dispatch_mode(
            self.info.running,
            alternate,
            Some(follow_up),
            Some(self.info.can_steer),
        )
    }

    /// `freshSessionAvailable`: a thread without messages is fresh already.
    pub fn can_start_fresh(&self, cx: &App) -> bool {
        capability(self.config(cx).as_deref(), "freshContext") == Some(&Value::Bool(true))
            && self.info.has_messages
            && !self.info.request_pending
            && self.queue.editing.is_none()
    }

    /// Sends the box on screen, or says why not and leaves it as it is.
    pub fn submit(&mut self, alternate: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.send_after_voice(alternate, cx) {
            return;
        }
        match self.active_box() {
            BoxId::Queued => self.save_edit(alternate, cx),
            BoxId::Answer { .. } => self.advance_question(window, cx),
            BoxId::Thread => self.submit_message(alternate, window, cx),
        }
        cx.notify();
    }

    /// Sends the message to this thread, then opens a new one in its project.
    pub fn send_and_start_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.active_box(), BoxId::Thread) {
            return;
        }
        if self.send_and_new_after_voice(cx) {
            return;
        }
        self.then_new = true;
        self.submit(false, window, cx);
        // Nothing left to wait for when the message was refused or kept back.
        let draft = self.draft(&BoxId::Thread, window, cx);
        if draft.sending.is_none() && draft.held_send.is_none() {
            self.then_new = false;
        }
    }

    fn submit_message(&mut self, alternate: bool, window: &mut Window, cx: &mut Context<Self>) {
        let can_start_fresh = self.can_start_fresh(cx);
        let is_connected = self.is_connected(cx);
        let can_operate = self.can_operate(cx);
        let has_project = self.thread_id().is_some() || self.project.is_some();
        let has_model = self.selection(cx).is_some();
        let side_reason = self
            .context()
            .and_then(|context| gate(context.read(cx), can_operate, cx).reason);
        // The web blocks sending while the thread is rewound.
        if self.is_rewinding() {
            return;
        }
        let draft = self.draft(&BoxId::Thread, window, cx);
        if draft.is_blank(cx) {
            return;
        }
        let text = draft.text(cx);
        let prompt = js_trim(&text);
        let only_text = draft.has_no_files() && draft.used_contexts(&text).is_empty();
        if can_start_fresh && only_text && is_clear_composer_command(prompt) {
            draft.set_text("", window, cx);
            draft.fresh_session = true;
            draft.notice = None;
            self.edited(&BoxId::Thread, window, cx);
            return;
        }
        let side = parse_side_chat_command(prompt);
        let side_refused = side.as_ref().and(side_reason);
        let refusal = if draft.sending.is_some() {
            Some(still_sending())
        } else if let Some(reason) = side_refused {
            Some(Notice::error(copy::SIDE_CHAT_NOT_STARTED).detail(reason))
        } else if is_usage_limits_command(prompt) {
            Some(Notice::error(copy::UNAVAILABLE))
        } else if let Some(notice) = length_notice(prompt) {
            Some(notice)
        } else if !can_operate {
            Some(Notice::error(copy::CANNOT_CHANGE_THREADS))
        } else if !is_connected {
            Some(not_connected())
        } else if !has_project {
            Some(Notice::error(copy::NO_PROJECT).detail(copy::NO_PROJECT_DETAIL))
        } else if !has_model {
            Some(Notice::error(copy::NO_PROVIDER))
        } else {
            None
        };
        if refusal.is_some() {
            draft.notice = refusal;
            return;
        }
        if !draft.preparing.is_empty() {
            draft.held_send = Some(alternate);
            return;
        }
        // A side question leaves what this thread waits for alone.
        if let Some(question) = side {
            if question.is_empty() && only_text {
                draft.set_text("", window, cx);
                draft.notice = None;
                self.edited(&BoxId::Thread, window, cx);
                self.start_side_chat(None, cx);
            } else {
                self.send(alternate, window, cx);
            }
            return;
        }
        if self.answer_approvals(alternate, window, cx) {
            self.send(alternate, window, cx);
        }
    }

    /// Takes the message out of the box and sends it; a failure puts it back.
    pub fn send(&mut self, alternate: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model_selection) = self.selection(cx) else {
            return;
        };
        let mode = self.dispatch_mode(alternate, cx);
        let can_start_fresh = self.can_start_fresh(cx);
        let draft = self.draft(&BoxId::Thread, window, cx);
        let outgoing = draft.start_sending(window, cx);
        let mut context = used_contexts(&outgoing.contexts, &outgoing.text);
        let mut prompt = js_trim(&outgoing.text).to_owned();
        if let Some(record) = &outgoing.reply_to {
            prompt = replying(record, &prompt);
            context.push(record.clone());
        }
        let side = parse_side_chat_command(&prompt);
        if let Some(question) = &side {
            prompt.clone_from(question);
        }
        let names: Vec<(bool, &str)> = (outgoing.attachments.iter())
            .map(|held| (held.is_image, held.name.as_str()))
            .collect();
        let title_seed =
            derive_thread_title_seed(&composer_context_references_to_labels(&prompt), &names);
        let text = if prompt.is_empty() {
            ATTACHMENT_ONLY_BOOTSTRAP_PROMPT.to_owned()
        } else {
            prompt
        };
        self.recalled = None;
        self.menu.close();
        let Some(thread_id) = self.thread_id().map(str::to_owned) else {
            match self.picks.fanout.clone() {
                Some(models) => self.launch_many(text, title_seed, context, models, outgoing, cx),
                None => {
                    // The other way of sending a first message leaves the composer open.
                    let stay = alternate;
                    self.launch(
                        text,
                        title_seed,
                        context,
                        model_selection,
                        outgoing,
                        stay,
                        cx,
                    );
                }
            }
            return;
        };
        let fresh_context = outgoing.fresh_session && can_start_fresh;
        let queued = self.info.running && (mode == ComposerDispatchMode::Queue || fresh_context);
        let draft = self.drafts.get_mut(&BoxId::Thread);
        if let Some(sending) = draft.and_then(|draft| draft.sending.as_mut()) {
            sending.queued = queued;
        }
        let message = Message {
            thread_id,
            text,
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
        if side.is_some() {
            // The side chat is new, so there is no turn to steer and no session to leave.
            let message = Message {
                mode: ComposerDispatchMode::Auto,
                fresh_context: false,
                ..message
            };
            self.start_side_chat(Some(message), cx);
            return;
        }
        self.ask(cx, |data| deliver(data, message), Self::sent);
    }

    pub(super) fn sent(
        &mut self,
        result: Result<(), SendError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let then_new = std::mem::take(&mut self.then_new);
        if then_new
            && result.is_ok()
            && let Some(project) = &self.project
        {
            crate::shell::navigate(format!("/new?project={}", project.id()), cx);
        }
        let draft = self.draft(&BoxId::Thread, window, cx);
        match result {
            Ok(()) => {
                draft.sending = None;
                draft.notice.take_if(|notice| !notice.is_error);
                self.picks.model = None;
            }
            Err(error) => {
                let sending = draft.sending.as_ref();
                let failure = match sending.and_then(|outgoing| outgoing.command) {
                    Some(COMPACT) => Some(copy::COMPACT_FAILED),
                    Some("/goal clear") => Some(copy::CLEAR_GOAL_FAILED),
                    Some(_) => Some(copy::RESUME_GOAL_FAILED),
                    None => None,
                };
                let notice = match failure {
                    Some(failure) => Notice::error(failure).detail(error.to_string()),
                    None => error.notice(),
                };
                draft.restore_failed(notice, window, cx);
                self.show_chips(&BoxId::Thread, cx);
            }
        }
        cx.notify();
    }

    /// The checked-out pull request, while the new thread still starts on its branch.
    fn checkout_to_link(&self, project: &str, cx: &App) -> Option<String> {
        let (branch, url) = checkout_of(project, cx)?;
        let context = self.context()?;
        let asked = context.read(cx).new_thread().branch.clone();
        (asked.as_deref() == Some(branch.as_str())).then_some(url)
    }

    #[expect(clippy::too_many_arguments, reason = "all of it is one message")]
    fn launch(
        &mut self,
        text: String,
        title_seed: String,
        context: Vec<Value>,
        model_selection: Value,
        outgoing: Outgoing,
        stay: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.project.clone() else {
            return;
        };
        // The one that was sent before, so that a lost answer cannot make two; else the draft's,
        // under which its terminals and panels were opened.
        let thread_id = match self.new_thread_id.clone().or_else(|| draft_id::claim(cx)) {
            Some(id) => Ok(id),
            None => uuid_v4(),
        };
        let runtime_mode = self.runtime_mode(cx);
        let profile = self.picks.profile.clone();
        let workspace = self.new_workspace(&project, cx);
        let link = self.checkout_to_link(project.id(), cx);
        let project_id = project.id().to_owned();
        let environment_id = self
            .config(cx)
            .and_then(|config| {
                let id = config.get("environment")?.get("environmentId")?.as_str()?;
                Some(id.to_owned())
            })
            .unwrap_or_else(|| crate::data::LOCAL_ENVIRONMENT.to_owned());
        self.new_thread_id = thread_id.as_ref().ok().cloned();
        let opened = thread_id.clone();
        self.ask(
            cx,
            |data| async move {
                let message = Launch {
                    thread_id: thread_id?,
                    project_id: project.id().to_owned(),
                    text,
                    attachments: outgoing.attachments,
                    title_seed,
                    model_selection,
                    runtime_mode,
                    context,
                    workspace,
                    profile,
                };
                launch(data, message).await
            },
            move |this, result, window, cx| {
                let started = result.is_ok();
                this.sent(result, window, cx);
                if started && let Ok(thread_id) = opened {
                    this.new_thread_id = None;
                    draft_id::spend(&thread_id, cx);
                    keep_checkout(&project_id, None, cx);
                    if let Some(url) = link {
                        link_pull_request(&thread_id, &url, cx);
                    }
                    if !stay {
                        crate::shell::navigate(format!("/{environment_id}/{thread_id}"), cx);
                    }
                }
            },
        );
    }

    pub fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(run_id), Some(thread_id)) = (
            self.info.active_run.clone(),
            self.thread_id().map(str::to_owned),
        ) else {
            return;
        };
        if self.stopping.is_some() || !self.can_operate(cx) {
            return;
        }
        if !self.is_connected(cx) {
            self.report(
                Notice::error(copy::STOP_FAILED).detail(copy::DISCONNECTED),
                window,
                cx,
            );
            return;
        }
        let config = self.config(cx);
        let stop = if capability(config.as_deref(), "threadStop") == Some(&Value::Bool(true)) {
            StopTurn::Thread
        } else {
            StopTurn::Run(run_id.clone())
        };
        self.stopping = Some(run_id.clone());
        self.ask(
            cx,
            |data| async move { Ok(data.thread_commands()?.stop_turn(&thread_id, stop).await?) },
            |this, result, window, cx| {
                if let Err(error) = result {
                    this.stopping = None;
                    let notice = Notice::error(copy::STOP_FAILED).detail(error.to_string());
                    this.report(notice, window, cx);
                }
            },
        );
        // Offers Stop again when the run does not end.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STOP_PENDING).await;
            let _ = this.update(cx, |this, cx| {
                if this.stopping.as_ref() == Some(&run_id) {
                    this.stopping = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// `manualCompactionUnavailableReason`
    pub fn compaction_blocked(&self, cx: &App) -> Option<&'static str> {
        let config = self.config(cx);
        let provider = config
            .as_deref()
            .zip(self.info.instance_id())
            .and_then(|(config, id)| find_provider(config, id));
        let commands = provider.and_then(|provider| provider.get("slashCommands")?.as_array());
        let supported = commands
            .into_iter()
            .flatten()
            .any(|command| command.get("name").is_some_and(|name| name == "compact"));
        let loading = (self.seen.as_ref()).is_some_and(|state| state.status != ThreadStatus::Live);
        if config.is_none() || !self.is_connected(cx) {
            Some("Reconnect the environment before compacting.")
        } else if !self.info.is_loaded() {
            Some("Wait for the thread to finish loading.")
        } else if !supported {
            Some("This provider does not support compaction.")
        } else if !self.info.compactable {
            Some("This thread has no earlier conversation to compact yet.")
        } else if self.info.running {
            Some("Wait for the current turn to finish before compacting.")
        } else if self.info.request_pending {
            Some("Answer the pending request before compacting.")
        } else if loading {
            Some("Wait for the thread to finish loading.")
        } else {
            None
        }
    }

    /// Sends `/compact` alone; the draft stays.
    pub fn compact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reason = self.compaction_blocked(cx);
        if let Some(reason) = reason {
            let notice = Notice::error("Can't compact this thread").detail(reason);
            self.report(notice, window, cx);
            return;
        }
        self.send_command(COMPACT, window, cx);
    }

    /// Sends a command of the provider, such as `/goal clear`, beside the draft.
    pub fn send_command(
        &mut self,
        command: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(refusal) = self.refusal(cx) {
            self.report(refusal, window, cx);
            return;
        }
        let selection = self.info.model_selection.clone();
        let thread_id = self.thread_id().map(str::to_owned);
        let (Some(thread_id), Some(model_selection)) = (thread_id, selection) else {
            return;
        };
        let draft = self.draft(&BoxId::Thread, window, cx);
        if draft.sending.is_some() {
            draft.notice = Some(still_sending());
            return;
        }
        draft.sending = Some(Outgoing {
            command: Some(command),
            ..Outgoing::default()
        });
        let message = Message {
            thread_id,
            text: command.to_owned(),
            attachments: Vec::new(),
            title_seed: command.to_owned(),
            model_selection,
            mode: ComposerDispatchMode::Auto,
            context: Vec::new(),
            fresh_context: false,
        };
        self.ask(cx, |data| deliver(data, message), Self::sent);
    }
}
/// `withReplyReference`: the message starts with the chip of the response it answers.
fn replying(record: &Value, prompt: &str) -> String {
    let id = record["contextId"].as_str().unwrap_or_default();
    let has_chip = collect_composer_context_references(prompt)
        .iter()
        .any(|reference| *reference.context_id == *id);
    if has_chip {
        return prompt.to_owned();
    }
    format!("{} {prompt}", format_composer_context_reference(record))
}

/// Links the thread that just started to the pull request it was checked out for. It is a
/// convenience: a refusal leaves the thread as it is.
fn link_pull_request(thread_id: &str, url: &str, cx: &mut Context<Composer>) {
    let Some((host, repository, number)) = parse_change_request_url(url) else {
        return;
    };
    let command = json!({
        "type": "thread.pull-request.link",
        "threadId": thread_id,
        "host": host,
        "repository": repository.to_lowercase(),
        "number": number,
        "url": url,
        "source": "manual",
    });
    dispatch(cx, command, |_, _, _| {});
}
