//! The list after an `@`, `/`, `$` or `#`, from
//! `apps/web/src/components/chat/useComposerMenuItems.ts`.

mod commands;
mod files;
mod lookup;
mod pull_requests;
mod view;

use std::sync::Arc;
use std::time::Duration;

use ortres_client::provider_skills::Plan;
use ortres_shared::composer_trigger::{ComposerTrigger, ComposerTriggerKind};
use serde_json::Value;

pub use self::commands::{Catalog, Catalogs};
pub use self::files::{Entry, SearchTarget};
pub use self::pull_requests::{ListTarget, NumberTarget};

use self::files::Files;
use self::lookup::Lookup;
use self::pull_requests::{Listed, PullRequests};
use super::backend::{Backend, Mailbox, Reply};
use super::thread_info::ThreadInfo;
use crate::i18n::I18n;

/// `COMPOSER_PATH_QUERY_DEBOUNCE_MS`
const SEARCH_DELAY_SECONDS: f64 = 0.12;
const PULL_REQUEST_DELAY_SECONDS: f64 = 0.18;

/// What accepting an item does.
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    /// Writes this and a space over what was typed.
    Insert(String),
    /// The same, for text that refers to a context record.
    Refer {
        text: String,
        record: Value,
    },
    FreshSession,
    Compact,
}

#[derive(Clone, Debug, PartialEq)]
struct Item {
    label: String,
    description: String,
    badge: Option<String>,
    choice: Choice,
    is_path: bool,
}

impl Item {
    fn insert(label: &str, text: String) -> Self {
        Self {
            label: label.to_owned(),
            description: String::new(),
            badge: None,
            choice: Choice::Insert(text),
            is_path: false,
        }
    }
}

/// The open thread, as far as the menu depends on it.
#[derive(Clone, Copy)]
pub struct Place<'a> {
    pub config: Option<&'a Arc<Value>>,
    /// `None` until the thread's folder is known.
    pub cwd: Option<&'a str>,
    pub info: &'a Arc<ThreadInfo>,
    /// How the server names the project's repository.
    pub repository: Option<&'a str>,
    pub show_skills: bool,
    pub can_start_fresh: bool,
    pub can_compact: bool,
    /// Why `/compact` cannot run now.
    pub compaction_blocked: Option<&'static str>,
}

impl Place<'_> {
    fn catalog(&self) -> Option<Catalog> {
        Some(Catalog {
            instance_id: self.info.instance_id()?.to_owned(),
            cwd: self.cwd?.to_owned(),
        })
    }
}

/// What the items were built from, to see when they are out of date.
#[derive(PartialEq)]
struct Built {
    config: Option<*const Value>,
    info: *const ThreadInfo,
    cwd: Option<String>,
    repository: Option<String>,
    flags: [bool; 3],
    compaction_blocked: Option<&'static str>,
}

impl Built {
    fn from(place: &Place<'_>) -> Self {
        Self {
            config: place.config.map(Arc::as_ptr),
            info: Arc::as_ptr(place.info),
            cwd: place.cwd.map(str::to_owned),
            repository: place.repository.map(str::to_owned),
            flags: [place.show_skills, place.can_start_fresh, place.can_compact],
            compaction_blocked: place.compaction_blocked,
        }
    }
}

#[derive(Default)]
pub struct Menu {
    trigger: Option<ComposerTrigger>,
    /// Where the word starts that Escape closed the menu for.
    dismissed_at: Option<usize>,
    files: Files,
    pull_requests: PullRequests,
    catalogs: Catalogs,
    /// When to see whether the skills have to be looked for again.
    check_catalog_at: Option<i64>,
    catalog: Option<Catalog>,
    items: Vec<Item>,
    built: Option<Built>,
    empty_text: String,
    highlighted: usize,
    scroll_to_highlighted: bool,
    height: f32,
}

impl Menu {
    /// Closes the menu for another thread.
    pub fn reset(&mut self) {
        *self = Self {
            catalogs: std::mem::take(&mut self.catalogs),
            ..Self::default()
        };
    }

    pub fn is_open(&self) -> bool {
        self.trigger.is_some()
    }

    pub fn has_items(&self) -> bool {
        self.is_open() && !self.items.is_empty()
    }

    /// The caret is not in a word the menu is for.
    pub fn leave(&mut self) {
        self.dismissed_at = None;
        self.close();
    }

    /// Follows the caret.
    pub fn track(&mut self, trigger: ComposerTrigger, place: &Place<'_>, i18n: &I18n, now: f64) {
        if self.dismissed_at == Some(trigger.range_start) {
            self.close();
            return;
        }
        self.dismissed_at = None;
        let changed = self
            .trigger
            .as_ref()
            .is_none_or(|held| (held.kind, &held.query) != (trigger.kind, &trigger.query));
        let query = &trigger.query;
        match trigger.kind {
            ComposerTriggerKind::Path => {
                self.files.look_up(place.cwd, query, now);
                self.files.read_config(place.config);
            }
            ComposerTriggerKind::PullRequest => self.pull_requests.look_up(place, query, now),
            ComposerTriggerKind::SlashCommand | ComposerTriggerKind::Skill => {
                let catalog = place.catalog();
                if changed || self.catalog != catalog {
                    self.check_catalog_at = Some(0);
                }
                self.catalog = catalog;
            }
        }
        self.trigger = Some(trigger);
        if changed {
            self.highlighted = 0;
            self.scroll_to_highlighted = true;
        }
        let built = Built::from(place);
        if changed || self.built.as_ref() != Some(&built) {
            self.rebuild(place, i18n);
            self.built = Some(built);
        }
    }

    fn close(&mut self) {
        self.trigger = None;
        self.files.search().aim(None, None);
        self.pull_requests.leave();
        self.check_catalog_at = None;
        self.built = None;
    }

    fn is_searching(&self, trigger: &ComposerTrigger) -> bool {
        match trigger.kind {
            ComposerTriggerKind::Path => self.files.is_searching(),
            ComposerTriggerKind::PullRequest => self.pull_requests.is_searching(&trigger.query),
            ComposerTriggerKind::SlashCommand | ComposerTriggerKind::Skill => {
                self.catalogs.is_scanning(self.catalog.as_ref())
            }
        }
    }

    fn rebuild(&mut self, place: &Place<'_>, i18n: &I18n) {
        let Some(trigger) = &self.trigger else {
            return;
        };
        let query = &trigger.query;
        self.items = match trigger.kind {
            ComposerTriggerKind::Path => self.files.items(query),
            ComposerTriggerKind::PullRequest => self.pull_requests.items(place, query, i18n),
            ComposerTriggerKind::SlashCommand => {
                commands::slash_items(&self.catalogs, place, trigger, i18n)
            }
            ComposerTriggerKind::Skill => commands::skill_items(&self.catalogs, place, query, i18n),
        };
        let searching = self.is_searching(trigger);
        self.empty_text = match (trigger.kind, self.files.failure()) {
            (ComposerTriggerKind::Path, Some(failure)) => i18n.t(failure),
            (ComposerTriggerKind::Path, None) if searching => {
                i18n.t("Searching workspace files...")
            }
            (ComposerTriggerKind::Path, None) => i18n.t("No matching files or folders."),
            (ComposerTriggerKind::PullRequest, _) => {
                self.pull_requests.empty_text(place, query, i18n)
            }
            _ if searching => i18n.t("Searching workspace skills..."),
            (ComposerTriggerKind::Skill, _) => {
                i18n.t("No skills found. Try / to browse provider commands.")
            }
            (ComposerTriggerKind::SlashCommand, _) => i18n.t("No matching command."),
        };
        self.highlighted = self.highlighted.min(self.items.len().saturating_sub(1));
    }

    /// Sends the questions that are due.
    pub fn poll(&mut self, backend: &dyn Backend, mailbox: &Mailbox, now: f64, now_ms: i64) {
        if !self.is_open() {
            return;
        }
        let wake = |wait: f64| {
            let wait = Duration::from_secs_f64(wait);
            mailbox.ctx.request_repaint_after(wait);
        };
        match self.files.search().due(SEARCH_DELAY_SECONDS, now) {
            Ok(Some(target)) => backend.search(target, mailbox.clone()),
            Ok(None) => {}
            Err(wait) => wake(wait),
        }
        let PullRequests {
            recent, searched, ..
        } = &mut self.pull_requests;
        for list in [recent, searched] {
            match list.due(PULL_REQUEST_DELAY_SECONDS, now) {
                Ok(Some(target)) => backend.list_pull_requests(target, mailbox.clone()),
                Ok(None) => {}
                Err(wait) => wake(wait),
            }
        }
        // The list usually has it, and answers for free.
        if !self.pull_requests.recent.is_waiting() {
            match self
                .pull_requests
                .exact
                .due(PULL_REQUEST_DELAY_SECONDS, now)
            {
                Ok(Some(target)) if self.pull_requests.is_listed(&target) => {
                    self.pull_requests.exact.answer(target, Ok(None));
                    self.out_of_date(mailbox);
                }
                Ok(Some(target)) => backend.pull_request(target, mailbox.clone()),
                Ok(None) => {}
                Err(wait) => wake(wait),
            }
        }
        if self.check_catalog_at.is_some_and(|at| at <= now_ms)
            && let Some(catalog) = self.catalog.clone()
        {
            let config = backend.config();
            match self.catalogs.plan(config.as_deref(), &catalog, now_ms) {
                Plan::Refresh(requested_at) => {
                    self.check_catalog_at = None;
                    self.out_of_date(mailbox);
                    backend.scan(catalog, requested_at, mailbox.clone());
                }
                Plan::RecheckAt(at) => {
                    self.check_catalog_at = Some(at);
                    wake((at - now_ms) as f64 / 1_000.0);
                }
                Plan::Rest => self.check_catalog_at = None,
            }
        }
    }

    fn out_of_date(&mut self, mailbox: &Mailbox) {
        self.built = None;
        mailbox.ctx.request_repaint();
    }

    /// Takes the answers the menu asked for; gives back any other reply.
    pub fn receive(&mut self, reply: Reply, now_ms: i64) -> Option<Reply> {
        let words = |error: ortres_client::thread_commands::CommandError| error.to_string();
        match reply {
            Reply::Found { target, result } => {
                self.files.search().answer(target, result.map_err(words));
            }
            Reply::Scanned {
                catalog,
                requested_at,
                result,
            } => {
                let result = result.ok();
                self.catalogs
                    .receive(catalog, requested_at, result.as_ref(), now_ms);
                self.check_catalog_at = Some(0);
            }
            Reply::PullRequests { target, result } => {
                let listed = result.map(|result| Listed::read(&result, &target.project_id));
                let list = if target.query.is_none() {
                    &mut self.pull_requests.recent
                } else {
                    &mut self.pull_requests.searched
                };
                list.answer(target, listed.map_err(words));
            }
            Reply::PullRequest { target, result } => {
                // Not every number is a pull request; the list's own words say so.
                let found = result
                    .ok()
                    .as_ref()
                    .and_then(ortres_client::composer_pull_requests::PullRequest::read);
                self.pull_requests.exact.answer(target, Ok(found));
            }
            other => return Some(other),
        }
        self.built = None;
        None
    }

    pub fn dismiss(&mut self) {
        self.dismissed_at = self.trigger.as_ref().map(|trigger| trigger.range_start);
        self.close();
    }

    pub fn move_highlight(&mut self, down: bool) {
        let count = self.items.len();
        if count > 0 {
            let step = if down { 1 } else { count - 1 };
            self.highlighted = (self.highlighted + step) % count;
            self.scroll_to_highlighted = true;
        }
    }

    /// The highlighted item and what it replaces. `None` while the files shown answer an older
    /// query.
    pub fn accept(&self) -> Option<(ComposerTrigger, Choice)> {
        let item = self.items.get(self.highlighted)?;
        if item.is_path && self.files.is_searching() {
            return None;
        }
        Some((self.trigger.clone()?, item.choice.clone()))
    }

    #[cfg(test)]
    pub fn labels(&self) -> Vec<&str> {
        self.items.iter().map(|item| item.label.as_str()).collect()
    }
}
