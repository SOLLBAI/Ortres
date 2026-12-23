//! The palette's rows and their order, from `CommandPalette.tsx` and `CommandPalette.logic.ts`.

use std::collections::HashMap;

use super::rows::{is_listed, opens, pull_requests, sort_input};
use super::search::Hit;
use crate::i18n::I18n;
use crate::notifications::{ThreadSnoozeShell, effective_snoozed};
use crate::shortcuts::{Binding, WhenContext, shortcut_label};
use crate::unported::{Screen, SettingsSection};
use crate::views::Action;
use crate::views::changes::Selection;
use ortres_client::store::ShellSnapshot;
use ortres_client::thread_sort::{
    SidebarThreadSortOrder, get_thread_sort_timestamp, to_sortable_timestamp,
};
use ortres_shared::palette_search::{
    PALETTE_MESSAGE_LIMIT, PALETTE_SECONDARY_LIMIT, PALETTE_THREAD_LIMIT, RankMessageOptions,
    RankableMatch, SearchGroup, SearchTermsMatch, ThreadSearchMatch, ThreadSearchOptions,
    ThreadSearchSubject, fold_search_query, rank_message_matches, rank_search_groups,
    score_search_terms, score_thread_search, thread_recent_use,
};

const RECENT_THREAD_LIMIT: usize = 12;

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Tells rows apart, as the web app's `value` does.
    pub value: String,
    pub title: String,
    /// The second line: where a thread lives, why it matched, or the matching message.
    pub detail: String,
    /// A relative time or a shortcut, at the right end.
    pub trailing: String,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub label: String,
    pub items: Vec<Item>,
}

struct Command {
    item: Item,
    terms: Vec<String>,
}

struct Thread {
    item: Item,
    subject: ThreadSearchSubject,
    current: bool,
}

struct Project {
    item: Item,
    terms: Vec<String>,
}

/// Everything the palette can list, built once per change of its sources.
#[derive(Default)]
pub struct Corpus {
    commands: Vec<Command>,
    threads: Vec<Thread>,
    /// Index into `threads` by thread id.
    by_id: HashMap<String, usize>,
    projects: Vec<Project>,
    now: f64,
}

pub struct Sources<'a> {
    pub i18n: &'a I18n,
    pub bindings: &'a [Binding],
    pub context: WhenContext,
    /// `None` before the first snapshot or without a session.
    pub shell: Option<(&'a str, &'a ShellSnapshot)>,
    pub screen: &'a Screen,
    pub now_ms: i64,
}

fn elapsed_label(i18n: &I18n, iso: Option<&str>, now_ms: i64) -> String {
    let Some(at) = to_sortable_timestamp(iso) else {
        return String::new();
    };
    let seconds = (now_ms - at).max(0) / 1000;
    let (message, count) = match seconds {
        ..60 => return i18n.t("just now"),
        60..3600 => ("{count}m ago", seconds / 60),
        3600..86_400 => ("{count}h ago", seconds / 3600),
        _ => ("{count}d ago", seconds / 86_400),
    };
    i18n.with(message, &[("count", &count.to_string())])
}

fn open_thread(environment_id: &str, thread_id: &str) -> Action {
    Action::Open(Screen::Thread {
        environment_id: environment_id.to_owned(),
        thread_id: thread_id.to_owned(),
    })
}

fn commands(sources: &Sources<'_>) -> Vec<Command> {
    let i18n = sources.i18n;
    let command = |value: &str, title: &str, terms: &[&str], shortcut: &str, action| {
        let title = i18n.t(title);
        Command {
            terms: std::iter::once(title.clone())
                .chain(terms.iter().map(|term| (*term).to_owned()))
                .collect(),
            item: Item {
                value: value.to_owned(),
                title,
                detail: String::new(),
                trailing: shortcut_label(sources.bindings, shortcut, &sources.context)
                    .unwrap_or_default(),
                action,
            },
        }
    };
    let changes = command(
        "action:open-changes",
        "Open changes",
        &[
            "changes",
            "diff",
            "patch",
            "review",
            "working tree",
            "files",
        ],
        "diff.toggle",
        Action::ShowChanges(Selection::Thread),
    );
    let on_thread = matches!(sources.screen, Screen::Thread { .. });
    let mut commands = vec![
        command(
            "action:new-thread",
            "New thread",
            &["new thread", "chat", "create", "draft"],
            "chat.new",
            Action::Open(Screen::NewThread),
        ),
        command(
            "action:change-appearance",
            "Change appearance",
            &[
                "change appearance",
                "light",
                "dark",
                "system",
                "mode",
                "toggle",
                "theme",
            ],
            "appearance.cycle",
            Action::ToggleTheme,
        ),
        command(
            "action:settings",
            "Open settings",
            &["settings", "preferences", "configuration", "keybindings"],
            "",
            Action::Open(Screen::Settings(SettingsSection::Root)),
        ),
    ];
    if on_thread {
        commands.insert(1, changes);
    }
    commands
}

impl Corpus {
    pub fn build(sources: &Sources<'_>) -> Self {
        let mut corpus = Self {
            commands: commands(sources),
            now: sources.now_ms as f64,
            ..Self::default()
        };
        let Some((environment_id, snapshot)) = sources.shell else {
            return corpus;
        };
        let i18n = sources.i18n;
        let project_titles: HashMap<&str, &str> = snapshot
            .projects
            .iter()
            .filter_map(|project| Some((project.id(), project.str("title")?)))
            .collect();
        let open = match sources.screen {
            Screen::Thread { thread_id, .. } => Some(thread_id.as_str()),
            _ => None,
        };
        // Where picking a project lands: its latest thread that is not put away.
        let mut latest: HashMap<&str, (i64, &str)> = HashMap::new();
        for row in snapshot.threads.iter().filter(|row| is_listed(row)) {
            let project_id = row.str("projectId").unwrap_or_default();
            let project_title = project_titles.get(project_id).copied();
            let activity_at =
                get_thread_sort_timestamp(&sort_input(row), SidebarThreadSortOrder::UpdatedAt);
            let snooze = ThreadSnoozeShell {
                snoozed_until: row.str("snoozedUntil").map(str::to_owned),
                snoozed_at: None,
            };
            if row.str("settledOverride") != Some("settled")
                && !effective_snoozed(&snooze, sources.now_ms)
            {
                let at = activity_at.unwrap_or(i64::MIN);
                let held = latest.entry(project_id).or_insert((at, row.id()));
                if at > held.0 {
                    *held = (at, row.id());
                }
            }
            let title = row.str("title").unwrap_or_default().to_owned();
            let branch = row.str("branch").map(str::to_owned);
            let current = open == Some(row.id());
            let detail: Vec<String> = [
                project_title.map(str::to_owned),
                branch.as_ref().map(|branch| format!("#{branch}")),
                current.then(|| i18n.t("Current thread")),
            ]
            .into_iter()
            .flatten()
            .collect();
            let shown_at = row
                .str("latestUserMessageAt")
                .or_else(|| row.str("updatedAt"));
            corpus
                .by_id
                .insert(row.id().to_owned(), corpus.threads.len());
            corpus.threads.push(Thread {
                item: Item {
                    value: format!("thread:{environment_id}:{}", row.id()),
                    title: title.clone(),
                    detail: detail.join(" · "),
                    trailing: elapsed_label(i18n, shown_at, sources.now_ms),
                    action: open_thread(environment_id, row.id()),
                },
                subject: ThreadSearchSubject {
                    id: Some(row.id().to_owned()),
                    title,
                    branch,
                    project_title: project_title.map(str::to_owned),
                    environment_label: None,
                    pull_requests: pull_requests(row),
                    activity_at: activity_at.map(|at| at as f64),
                    opens: opens(row),
                },
                current,
            });
        }
        corpus.projects = snapshot
            .projects
            .iter()
            .map(|project| {
                let title = project.str("title").unwrap_or_default().to_owned();
                let root = project.str("workspaceRoot").unwrap_or_default().to_owned();
                Project {
                    terms: vec![title.clone(), root.clone()],
                    item: Item {
                        value: format!("project:{environment_id}:{}", project.id()),
                        title,
                        detail: root,
                        trailing: String::new(),
                        action: latest
                            .get(project.id())
                            .map_or(Action::Open(Screen::NewThread), |(_, thread_id)| {
                                open_thread(environment_id, thread_id)
                            }),
                    },
                }
            })
            .collect();
        corpus
    }

    /// The rows before anything is typed: the commands and the threads last used.
    fn root(&self, i18n: &I18n) -> Vec<Group> {
        let mut recent: Vec<&Thread> = self.threads.iter().filter(|t| !t.current).collect();
        recent.sort_by(|a, b| {
            thread_recent_use(&b.subject).total_cmp(&thread_recent_use(&a.subject))
        });
        groups([
            (
                i18n.t("Actions"),
                self.commands.iter().map(|c| c.item.clone()).collect(),
            ),
            (
                i18n.t("Recent Threads"),
                recent
                    .iter()
                    .take(RECENT_THREAD_LIMIT)
                    .map(|thread| thread.item.clone())
                    .collect(),
            ),
        ])
    }

    /// `filterCommandPaletteGroups`. `hits` come with the query they answer.
    pub fn search(&self, i18n: &I18n, query: &str, hits: &[Hit]) -> Vec<Group> {
        let actions_only = query.starts_with('>');
        let normalized = fold_search_query(query.strip_prefix('>').unwrap_or(query));
        if normalized.is_empty() {
            let mut root = self.root(i18n);
            if actions_only {
                root.truncate(1);
            }
            return root;
        }
        let mut sources = vec![SearchGroup {
            group: Kind::Commands,
            items: (0..self.commands.len()).collect(),
        }];
        if !actions_only {
            sources.push(SearchGroup {
                group: Kind::Threads,
                items: (0..self.threads.len()).collect(),
            });
            sources.push(SearchGroup {
                group: Kind::Projects,
                items: (0..self.projects.len()).collect(),
            });
        }
        let ranked = rank_search_groups(&sources, |&index, typos, kind| match kind {
            Kind::Commands => score_search_terms(&normalized, &self.commands[index].terms, typos)
                .map(Match::Terms),
            Kind::Projects => score_search_terms(&normalized, &self.projects[index].terms, typos)
                .map(Match::Terms),
            Kind::Threads => {
                let thread = &self.threads[index];
                let options = ThreadSearchOptions {
                    typos,
                    ..ThreadSearchOptions::default()
                };
                score_thread_search(&normalized, &thread.subject, self.now, options)
                    .map(|found| Match::Thread(found, thread.current))
            }
        });
        let threads_match = ranked.iter().any(|group| *group.group == Kind::Threads);
        let mut result = Vec::new();
        for group in ranked {
            let limit = match group.group {
                Kind::Threads => PALETTE_THREAD_LIMIT,
                _ if !actions_only && threads_match => PALETTE_SECONDARY_LIMIT,
                _ => usize::MAX,
            };
            let mut found = group.ranked;
            // The open thread stays last; the sort is stable, so score order holds.
            found.sort_by_key(|entry| entry.r#match.secondary());
            let items = found.iter().take(limit).map(|entry| {
                let index = *entry.item;
                match group.group {
                    Kind::Commands => self.commands[index].item.clone(),
                    Kind::Projects => self.projects[index].item.clone(),
                    Kind::Threads => {
                        let mut item = self.threads[index].item.clone();
                        if let Match::Thread(found, _) = &entry.r#match
                            && let Some(hint) =
                                found.explain.as_ref().and_then(|explain| explain.hint())
                        {
                            item.detail = format!("{}: {}", i18n.t(&hint.label), hint.text);
                        }
                        item
                    }
                }
            });
            let label = match group.group {
                Kind::Commands => "Actions",
                Kind::Threads => "Threads",
                Kind::Projects => "Projects",
            };
            result.push(Group {
                label: i18n.t(label),
                items: items.collect(),
            });
        }
        if !actions_only {
            let messages = self.messages(i18n, &normalized, hits, &result);
            if !messages.is_empty() {
                result.push(Group {
                    label: i18n.t("In messages"),
                    items: messages,
                });
            }
        }
        result
    }

    /// Threads whose messages match, best first, without those already listed.
    fn messages(&self, i18n: &I18n, query: &str, hits: &[Hit], listed: &[Group]) -> Vec<Item> {
        let thread = |hit: &Hit| self.by_id.get(&hit.thread_id).map(|i| &self.threads[*i]);
        let ranked = rank_message_matches(
            hits,
            |hit| thread(hit).map(|thread| &thread.subject),
            query,
            self.now,
            RankMessageOptions {
                without_title_matches: true,
                ..RankMessageOptions::default()
            },
        );
        ranked
            .into_iter()
            .take(PALETTE_MESSAGE_LIMIT)
            .filter_map(|hit| {
                let mut item = thread(hit)?.item.clone();
                let mut all = listed.iter().flat_map(|group| &group.items);
                if all.any(|shown| shown.value == item.value) {
                    return None;
                }
                item.detail.clone_from(&hit.snippet);
                if hit.created_at.is_some() {
                    item.trailing = elapsed_label(i18n, hit.created_at.as_deref(), self.now as i64);
                }
                Some(item)
            })
            .collect()
    }
}

fn groups(groups: impl IntoIterator<Item = (String, Vec<Item>)>) -> Vec<Group> {
    groups
        .into_iter()
        .filter(|(_, items)| !items.is_empty())
        .map(|(label, items)| Group { label, items })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Commands,
    Threads,
    Projects,
}

enum Match<'a> {
    Terms(SearchTermsMatch),
    /// With whether it is the open thread.
    Thread(ThreadSearchMatch<'a>, bool),
}

impl Match<'_> {
    fn secondary(&self) -> bool {
        matches!(self, Self::Thread(_, true))
    }

    fn inner(&self) -> &dyn RankableMatch {
        match self {
            Self::Terms(found) => found,
            Self::Thread(found, _) => found,
        }
    }
}

impl RankableMatch for Match<'_> {
    fn score(&self) -> f64 {
        self.inner().score()
    }
    fn quality(&self) -> f64 {
        self.inner().quality()
    }
    fn strong(&self) -> bool {
        self.inner().strong()
    }
    fn picked_at(&self) -> Option<f64> {
        self.inner().picked_at()
    }
    fn picked_exactly(&self) -> bool {
        self.inner().picked_exactly()
    }
    fn group_quality(&self) -> Option<f64> {
        // The open thread does not decide where its group sits.
        if self.secondary() {
            Some(0.0)
        } else {
            self.inner().group_quality()
        }
    }
    fn whole_words(&self) -> Option<bool> {
        self.inner().whole_words()
    }
}
