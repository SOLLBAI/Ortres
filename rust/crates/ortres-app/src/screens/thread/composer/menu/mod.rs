//! Screen C10 (Chat: the list after an `@`, `$`, `/` or `#`), from `useComposerMenuItems.ts` and
//! `ComposerCommandMenu.tsx`.

mod accept;
mod commands;
mod files;
mod lookup;
mod pull_requests;
#[cfg(test)]
mod tests;
mod view;

use std::sync::Arc;

use gpui_kit::Task;
use ortres_client::composer_pull_requests::PullRequest;
use ortres_client::provider_skills::Plan;
use ortres_shared::composer_trigger::{ComposerTrigger, ComposerTriggerKind};
use ortres_shared::js_text::js_trim;
use ortres_shared::palette_search::nfc;
use serde_json::Value;

use self::commands::{Catalog, Catalogs};
use self::files::{Entry, Files, SearchTarget};
use self::lookup::Lookup;
use self::pull_requests::{ListTarget, Listed, NumberTarget, PullRequests};

pub const SCREEN_ID: &str = "C10";
pub const IMPLEMENTED: bool = true;

/// The list belongs to the message box, so its page is the thread's.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// `COMPOSER_PATH_QUERY_DEBOUNCE_MS`
const SEARCH_DELAY_MS: i64 = 120;
const PULL_REQUEST_DELAY_MS: i64 = 180;

/// What accepting an item does.
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    /// Writes this and a space over what was typed.
    Insert(String),
    /// Writes the `$name` reference, or with a `:` trigger replaces it with the local skill body.
    Skill {
        text: String,
        path: Option<String>,
    },
    /// The same, for text that refers to a context record.
    Refer {
        text: String,
        record: Value,
    },
    OpenModels,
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

/// The thread, as far as the menu depends on it.
#[derive(Clone, Copy)]
pub struct Place<'a> {
    pub config: Option<&'a Arc<Value>>,
    /// `None` until the thread's folder is known.
    pub cwd: Option<&'a str>,
    pub instance_id: Option<&'a str>,
    pub project_id: &'a str,
    /// Those linked to the thread.
    pub pull_requests: &'a [PullRequest],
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
            instance_id: self.instance_id?.to_owned(),
            cwd: self.cwd?.to_owned(),
        })
    }
}

/// A question to the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    Files(SearchTarget),
    PullRequests(ListTarget),
    PullRequest(NumberTarget),
    /// Look for skills and commands again, asked at this time.
    Scan(Catalog, i64),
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
    empty_text: String,
    highlighted: usize,
    scroll: gpui_kit::UniformListScrollHandle,
    /// Asks the next question once typing paused.
    pub wake: Option<Task<()>>,
}

impl Menu {
    pub fn is_open(&self) -> bool {
        self.trigger.is_some()
    }

    pub fn has_items(&self) -> bool {
        self.is_open() && !self.items.is_empty()
    }

    /// Whether a suggestion shown for the active `@` search still matches `query` across spaces.
    pub fn matches_path_query(&self, query: &str) -> bool {
        let wanted = nfc(js_trim(query).trim_start_matches(['@', '.', '/'])).to_lowercase();
        if wanted.is_empty() {
            return true;
        }
        if self.files.is_searching() {
            return true;
        }
        self.items.iter().any(|item| {
            let label = nfc(&item.label).to_lowercase();
            let description = nfc(&item.description).to_lowercase();
            let path = if description.is_empty() {
                label.clone()
            } else {
                format!("{description}/{label}")
            };
            label.contains(&wanted) || path.contains(&wanted)
        })
    }

    /// The caret is not in a word the menu is for.
    pub fn leave(&mut self) {
        self.dismissed_at = None;
        self.close();
    }

    /// Follows the caret.
    pub fn track(&mut self, trigger: ComposerTrigger, place: &Place<'_>, now: i64) {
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
            self.show_highlighted();
        }
        self.rebuild(place);
    }

    pub fn close(&mut self) {
        self.trigger = None;
        self.files.search().aim(None, None);
        self.pull_requests.leave();
        self.check_catalog_at = None;
        self.wake = None;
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

    pub fn rebuild(&mut self, place: &Place<'_>) {
        let Some(trigger) = self.trigger.clone() else {
            return;
        };
        let query = &trigger.query;
        self.items = match trigger.kind {
            ComposerTriggerKind::Path => self.files.items(query),
            ComposerTriggerKind::PullRequest => self.pull_requests.items(place, query),
            ComposerTriggerKind::SlashCommand => {
                commands::slash_items(&self.catalogs, place, &trigger)
            }
            ComposerTriggerKind::Skill => commands::skill_items(&self.catalogs, place, query),
        };
        let searching = self.is_searching(&trigger);
        let continued = trigger.kind == ComposerTriggerKind::Path
            && query
                .chars()
                .any(|ch| matches!(ch, ' ' | '\n' | '\t' | '\r'));
        if continued && !searching && self.items.is_empty() {
            self.close();
            return;
        }
        let query = &trigger.query;
        self.empty_text = match trigger.kind {
            ComposerTriggerKind::PullRequest => self.pull_requests.empty_text(place, query),
            ComposerTriggerKind::Path => match self.files.failure() {
                Some(failure) => failure.to_owned(),
                None if searching => "Searching workspace files...".to_owned(),
                None => "No matching files or folders.".to_owned(),
            },
            _ if searching => "Searching workspace skills...".to_owned(),
            ComposerTriggerKind::Skill => {
                "No skills found. Try / to browse provider commands.".to_owned()
            }
            ComposerTriggerKind::SlashCommand => "No matching command.".to_owned(),
        };
        self.highlighted = self.highlighted.min(self.items.len().saturating_sub(1));
    }

    /// The questions that are due, and how long until the next one is.
    pub fn poll(&mut self, config: Option<&Value>, now: i64) -> (Vec<Question>, Option<i64>) {
        let (mut questions, mut next) = (Vec::new(), None);
        if !self.is_open() {
            return (questions, next);
        }
        let mut wake = |wait: i64| next = Some(next.map_or(wait, |next: i64| next.min(wait)));
        match self.files.search().due(SEARCH_DELAY_MS, now) {
            Ok(target) => questions.extend(target.map(Question::Files)),
            Err(wait) => wake(wait),
        }
        let PullRequests {
            recent, searched, ..
        } = &mut self.pull_requests;
        for list in [recent, searched] {
            match list.due(PULL_REQUEST_DELAY_MS, now) {
                Ok(target) => questions.extend(target.map(Question::PullRequests)),
                Err(wait) => wake(wait),
            }
        }
        // The list usually has it, and answers for free.
        if !self.pull_requests.recent.is_waiting() {
            match self.pull_requests.exact.due(PULL_REQUEST_DELAY_MS, now) {
                Ok(Some(target)) if self.pull_requests.is_listed(&target) => {
                    self.pull_requests.exact.answer(target, Ok(None));
                }
                Ok(target) => questions.extend(target.map(Question::PullRequest)),
                Err(wait) => wake(wait),
            }
        }
        if self.check_catalog_at.is_some_and(|at| at <= now)
            && let Some(catalog) = self.catalog.clone()
        {
            match self.catalogs.plan(config, &catalog, now) {
                Plan::Refresh(requested_at) => {
                    self.check_catalog_at = None;
                    questions.push(Question::Scan(catalog, requested_at));
                }
                Plan::RecheckAt(at) => {
                    self.check_catalog_at = Some(at);
                    wake(at - now);
                }
                Plan::Rest => self.check_catalog_at = None,
            }
        }
        (questions, next)
    }

    pub fn receive(&mut self, question: Question, result: Result<Value, String>, now: i64) {
        match question {
            Question::Files(target) => {
                let found = result.map(|found| Entry::read_all(&found));
                self.files.search().answer(target, found);
            }
            Question::Scan(catalog, requested_at) => {
                let result = result.ok();
                self.catalogs
                    .receive(catalog, requested_at, result.as_ref(), now);
                self.check_catalog_at = Some(0);
            }
            Question::PullRequests(target) => {
                let listed = result.map(|result| Listed::read(&result, &target.project_id));
                let list = if target.query.is_none() {
                    &mut self.pull_requests.recent
                } else {
                    &mut self.pull_requests.searched
                };
                list.answer(target, listed);
            }
            Question::PullRequest(target) => {
                // Not every number is a pull request; the list's own words say so.
                let found = result.ok().as_ref().and_then(PullRequest::read);
                self.pull_requests.exact.answer(target, Ok(found));
            }
        }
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
            self.show_highlighted();
        }
    }

    fn show_highlighted(&self) {
        self.scroll
            .scroll_to_item(self.highlighted, gpui_kit::ScrollStrategy::Center);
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
}
