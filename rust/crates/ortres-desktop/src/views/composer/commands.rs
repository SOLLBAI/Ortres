//! What accepting an item of the menu does, and the commands that run here instead of being
//! sent as text: `/clear` and `/compact`.

use eframe::egui::Context;
use ortres_client::composer_dispatch::ComposerDispatchMode;
use ortres_client::provider_skills::find_provider;
use ortres_client::store::ThreadStatus;
use ortres_shared::composer_trigger::detect_composer_trigger;
use serde_json::Value;

use super::backend::{Backend, DraftKey, Submission};
use super::draft::{Notice, Outgoing};
use super::menu::{Choice, Place};
use super::{Composer, capability, editor, editor_id, still_sending};
use crate::views::ViewContext;
use crate::views::settings::SHOW_SKILLS_IN_SLASH_MENU;

const COMPACT: &str = "/compact";

impl Composer {
    /// `freshSessionAvailable`: a thread without messages is fresh already.
    pub(super) fn can_start_fresh(&self, config: Option<&Value>) -> bool {
        let info = self.info();
        capability(config, "freshContext") == Some(&Value::Bool(true))
            && info.has_messages
            && !info.request_pending
            && self.editing().is_none()
    }

    /// `manualCompactionUnavailableReason`
    pub(super) fn compaction_blocked(&self, config: Option<&Value>) -> Option<&'static str> {
        let info = self.info();
        let provider = config
            .zip(info.instance_id())
            .and_then(|(config, id)| find_provider(config, id));
        let commands = provider.and_then(|provider| provider.get("slashCommands")?.as_array());
        let supported = commands
            .into_iter()
            .flatten()
            .any(|command| command.get("name").is_some_and(|name| name == "compact"));
        let loading = self
            .opened
            .as_ref()
            .and_then(|opened| opened.seen.as_ref())
            .is_some_and(|state| state.status != ThreadStatus::Live);
        if config.is_none() {
            Some("Reconnect the environment before compacting.")
        } else if !info.is_loaded() {
            Some("Wait for the thread to finish loading.")
        } else if !supported {
            Some("This provider does not support compaction.")
        } else if !info.compactable {
            Some("This thread has no earlier conversation to compact yet.")
        } else if info.running {
            Some("Wait for the current turn to finish before compacting.")
        } else if info.request_pending {
            Some("Answer the pending request before compacting.")
        } else if loading {
            Some("Wait for the thread to finish loading.")
        } else {
            None
        }
    }

    pub(super) fn accept(&mut self, ctx: &Context, key: &DraftKey, backend: Option<&dyn Backend>) {
        let (Some((trigger, choice)), Some(draft)) = (self.menu.accept(), self.drafts.get_mut(key))
        else {
            return;
        };
        let insertion = match &choice {
            Choice::Insert(text) | Choice::Refer { text, .. } => format!("{text} "),
            Choice::FreshSession | Choice::Compact => String::new(),
        };
        // `extendReplacementRangeForTrailingSpace`
        let space = draft.text[trigger.range_end..].starts_with(' ');
        let range = trigger.range_start..trigger.range_end + usize::from(space);
        let caret = trigger.range_start + insertion.len();
        editor::replace(
            ctx,
            editor_id(key),
            &mut draft.text,
            range,
            &insertion,
            caret,
        );
        if let Choice::Refer { record, .. } = &choice {
            draft.add_context(record.clone());
        }
        self.edited(key);
        match choice {
            Choice::FreshSession => self.set_fresh_session(key, true),
            Choice::Compact => self.compact(ctx, key, backend),
            Choice::Insert(_) | Choice::Refer { .. } => {}
        }
    }

    pub(super) fn set_fresh_session(&mut self, key: &DraftKey, fresh: bool) {
        self.drafts.entry(key.clone()).or_default().fresh_session = fresh;
    }

    /// Follows the caret with the menu.
    pub(super) fn track_menu(
        &mut self,
        ctx: &Context,
        cx: &ViewContext<'_>,
        key: &DraftKey,
        backend: Option<&dyn Backend>,
    ) {
        let id = editor_id(key);
        let text = self.drafts.get(key).map_or("", |draft| &draft.text);
        let range = editor::selection(ctx, id, text);
        let trigger = (range.is_empty() && ctx.memory(|memory| memory.has_focus(id)))
            .then(|| detect_composer_trigger(text, range.start))
            .flatten();
        let (Some(trigger), true) = (trigger, self.opened.is_some()) else {
            self.menu.leave();
            return;
        };
        let config = backend.and_then(Backend::config);
        let can_start_fresh = self.can_start_fresh(config.as_deref());
        let compaction_blocked = self.compaction_blocked(config.as_deref());
        let can_compact = self.editing().is_none() && self.open_question().is_none();
        let now = ctx.input(|input| input.time);
        if let Some(opened) = &self.opened {
            let place = Place {
                config: config.as_ref(),
                cwd: opened.cwd.as_deref(),
                info: &opened.info,
                repository: opened.repository.as_deref(),
                show_skills: cx.preferences.flag(SHOW_SKILLS_IN_SLASH_MENU),
                can_start_fresh,
                can_compact,
                compaction_blocked,
            };
            self.menu.track(trigger, &place, cx.i18n, now);
        }
    }

    /// Sends `/compact` alone; the draft stays.
    fn compact(&mut self, ctx: &Context, key: &DraftKey, backend: Option<&dyn Backend>) {
        let backend = backend.filter(|backend| backend.is_connected());
        let config = backend.and_then(Backend::config);
        let reason = self.compaction_blocked(config.as_deref());
        let selection = self.info().model_selection.clone();
        let (Some(backend), Some(model_selection), None) = (backend, selection, reason) else {
            let reason = reason.unwrap_or("Compaction is not available right now");
            self.drafts.entry(key.clone()).or_default().notice =
                Some(Notice::error("Can't compact this thread").then(reason));
            return;
        };
        let draft = self.drafts.entry(key.clone()).or_default();
        if draft.sending.is_some() {
            draft.notice = Some(still_sending());
            return;
        }
        draft.sending = Some(Outgoing {
            is_compaction: true,
            ..Outgoing::default()
        });
        let submission = Submission {
            key: key.clone(),
            text: COMPACT.to_owned(),
            attachments: Vec::new(),
            title_seed: COMPACT.to_owned(),
            model_selection,
            mode: ComposerDispatchMode::Auto,
            context: Vec::new(),
            fresh_context: false,
        };
        backend.send(submission, self.mailbox(ctx));
    }
}
