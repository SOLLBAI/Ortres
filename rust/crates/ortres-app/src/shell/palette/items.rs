//! What the palette lists: actions, threads and projects made from the server's rows, grouped
//! and ranked as `CommandPalette.logic.ts` does it.

use gpui_kit::assets::IconName;
use ortres_client::store::Row;
use ortres_client::thread_sort::{SidebarThreadSortOrder, get_thread_sort_timestamp};
use ortres_shared::palette_search::{
    PALETTE_SECONDARY_LIMIT, PALETTE_THREAD_LIMIT, RankableMatch, SearchGroup, SearchTermsMatch,
    ThreadSearchMatch, ThreadSearchOptions, ThreadSearchSubject, fold_search_query,
    rank_search_groups, score_search_terms, score_thread_search,
};
use ortres_shared::thread_links::{ScopedThreadRef, hosted_thread_link};
use serde_json::Value;

use super::strings;
use crate::screens::add_project::Start;
use crate::screens::add_project::model::HOSTS;
use crate::screens::pull_requests::detail::model::relative_time;
use crate::screens::search::SearchMode;
use crate::screens::worktrees::rules::Origin;
use crate::shell::sidebar::encode;
use crate::shell::sidebar::merge::Sources;
use crate::shell::sidebar::model::{is_listed, sort_input};
use crate::shell::sidebar::search::{opens, pull_requests};

/// `RECENT_THREAD_LIMIT`.
const RECENT_THREADS: usize = 12;
/// `ACTION_PREVIEW_LIMIT`.
const ACTION_PREVIEW: usize = 6;
/// `PRIMARY_ACTION_VALUES`: the actions that lead the list.
const PRIMARY_ACTIONS: [&str; 5] = [
    "action:new-thread",
    "action:new-thread-in",
    "action:new-project",
    "action:add-project",
    "action:clone-project",
];

/// Everything the items are made from.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub projects: &'a [Row],
    pub threads: &'a [Row],
    pub environment_id: &'a str,
    /// The thread the page shows.
    pub open_thread: Option<&'a str>,
    /// `config.scratchWorkspaceRoot`.
    pub scratch_root: Option<&'a str>,
    pub issues: bool,
    /// Workflows are on in the server's Labs.
    pub workflows: bool,
    /// The server searches inside a thread.
    pub thread_find: bool,
    /// The server organizes projects and this connection may change them.
    pub can_pin: bool,
    pub now_ms: i64,
    /// Which environment each row is from; `None` for recorded rows.
    pub sources: Option<&'a Sources>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Root,
    NewThreadIn,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Run {
    /// The plugin manager.
    Plugins,
    Navigate(String),
    OpenPage(Page),
    ParallelWorktrees,
    ToggleActions,
    /// A new thread without a project.
    StartScratch,
    Pin {
        project_id: String,
        pinned: bool,
    },
    Copy {
        text: String,
        done: &'static str,
    },
    FindInThread,
    /// Opens a thread with its search on the matched message.
    FindMessage {
        path: String,
        thread: String,
        query: String,
        entry: Option<String>,
    },
    OpenChanges,
    Search(SearchMode),
    AddProject(Start),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub value: String,
    pub title: String,
    pub description: Option<String>,
    pub time: Option<String>,
    pub icon: IconName,
    /// The command whose key shows beside the title.
    pub shortcut: Option<&'static str>,
    pub run: Run,
    /// What a search matches: the name first, then hidden words.
    terms: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub label: &'static str,
    pub items: Vec<Item>,
}

/// `PALETTE_MESSAGE_LIMIT`.
const MESSAGE_LIMIT: usize = 10;

/// What to search the thread for: the query where the message has it as typed, else its longest
/// word.
fn matched_text(query: &str, snippet: &str) -> String {
    if snippet.to_lowercase().contains(&query.to_lowercase()) {
        return query.to_owned();
    }
    let longest = query
        .split_whitespace()
        .max_by_key(|word| word.chars().count());
    longest.unwrap_or(query).to_owned()
}

fn written_at(found: &Value) -> Option<&str> {
    found.get("messageCreatedAt").and_then(Value::as_str)
}

/// The threads whose messages the server matched, without those already listed: the best match
/// first, then the newest.
pub fn message_group(
    source: Source<'_>,
    query: &str,
    matches: &[Value],
    listed: &[Group],
) -> Option<Group> {
    let mut matches: Vec<&Value> = matches.iter().collect();
    let quality = |found: &Value| found.get("quality").and_then(Value::as_f64);
    matches.sort_by(|a, b| {
        let best = quality(b)
            .unwrap_or_default()
            .total_cmp(&quality(a).unwrap_or_default());
        best.then_with(|| written_at(b).cmp(&written_at(a)))
    });
    let mut items: Vec<Item> = Vec::new();
    for found in matches {
        let Some(id) = found.get("threadId").and_then(Value::as_str) else {
            continue;
        };
        let value = format!("thread:{id}");
        let is_shown = items.iter().any(|item| item.value == value)
            || listed
                .iter()
                .flat_map(|group| &group.items)
                .any(|item| item.value == value);
        let thread = source
            .threads
            .iter()
            .find(|thread| thread.id() == id && is_listed(thread));
        let (false, Some(thread)) = (is_shown, thread) else {
            continue;
        };
        let mut entry = source.thread_item(thread);
        entry.description = found
            .get("snippet")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Run::Navigate(path) = &entry.run {
            let snippet = found.get("snippet").and_then(Value::as_str);
            entry.run = Run::FindMessage {
                path: path.clone(),
                thread: id.to_owned(),
                query: matched_text(query, snippet.unwrap_or_default()),
                entry: found
                    .get("messageId")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            };
        }
        if let Some(at) = written_at(found) {
            entry.time = Some(relative_time(at, source.now_ms));
        }
        items.push(entry);
        if items.len() == MESSAGE_LIMIT {
            break;
        }
    }
    (!items.is_empty()).then_some(Group {
        label: strings::IN_MESSAGES,
        items,
    })
}

/// The pull request the thread stands on: the newest open link, else the newest one. The web
/// app takes the top of a stack instead.
fn pull_request_url(thread: &Row) -> Option<&str> {
    let links = thread.get("pullRequests").and_then(Value::as_array);
    let newest = links
        .into_iter()
        .flatten()
        .filter(|link| link.get("source").and_then(Value::as_str) != Some("stack-dismissed"))
        .max_by_key(|link| {
            let state = link.pointer("/snapshot/state").and_then(Value::as_str);
            let open = state.is_none_or(|state| state == "open");
            let linked = link.get("linkedAt").and_then(Value::as_str);
            (open, linked.unwrap_or_default())
        });
    newest
        .or_else(|| thread.get("linkedPullRequest"))
        .or_else(|| thread.get("branchPullRequest"))
        .and_then(|link| link.get("url"))
        .and_then(Value::as_str)
}

fn item(value: &str, title: &str, icon: IconName, run: Run, hidden: &[&str]) -> Item {
    Item {
        value: value.to_owned(),
        title: title.to_owned(),
        description: None,
        time: None,
        icon,
        shortcut: None,
        run,
        terms: std::iter::once(title)
            .chain(hidden.iter().copied())
            .map(str::to_owned)
            .collect(),
    }
}

impl<'a> Source<'a> {
    fn project(&self, id: &str) -> Option<&'a Row> {
        self.projects.iter().find(|project| project.id() == id)
    }

    fn thread(&self) -> Option<&'a Row> {
        let open = self.open_thread?;
        self.threads.iter().find(|thread| thread.id() == open)
    }

    fn is_scratch(&self, project: &Row) -> bool {
        project.get("isScratch") == Some(&Value::Bool(true))
            || self
                .scratch_root
                .is_some_and(|root| project.str("workspaceRoot") == Some(root))
    }

    /// The project of the open thread, else the first one.
    fn current_project(&self) -> Option<&'a Row> {
        self.thread()
            .and_then(|thread| self.project(thread.str("projectId")?))
            .filter(|project| !self.is_scratch(project))
            .or_else(|| {
                self.projects
                    .iter()
                    .find(|project| !self.is_scratch(project))
            })
    }

    fn environment_of(&self, id: &str) -> &str {
        let owner = self.sources.and_then(|sources| sources.environment_of(id));
        owner.unwrap_or(self.environment_id)
    }

    /// A project of another machine names it, so that the new thread is made there.
    fn new_thread_path(&self, project_id: &str) -> String {
        let path = format!("/new?project={}", encode(project_id));
        let elsewhere = self
            .sources
            .is_some_and(|sources| sources.machine_of(project_id).is_some());
        if elsewhere {
            let environment = encode(self.environment_of(project_id));
            format!("{path}&environment={environment}")
        } else {
            path
        }
    }

    /// The project's own server says whether it organizes projects.
    fn can_pin(&self, project: &Row) -> bool {
        let pointer = "/environment/capabilities/projectOrganization";
        let owner = self
            .sources
            .and_then(|sources| sources.config_of(project.id()));
        self.can_pin
            && owner.is_none_or(|config| config.pointer(pointer) == Some(&Value::Bool(true)))
    }

    fn actions(&self) -> Vec<Item> {
        let mut actions = Vec::new();
        if let Some(project) = self.current_project() {
            let title = project.str("title").unwrap_or_default();
            let mut new_thread = item(
                "action:new-thread",
                &strings::NEW_THREAD_IN_PROJECT.replace("{project}", title),
                IconName::SquarePen,
                Run::Navigate(self.new_thread_path(project.id())),
                &["new thread", "chat", "create", "draft"],
            );
            new_thread.shortcut = Some("chat.newLocal");
            actions.push(new_thread);
            actions.push(item(
                "action:new-thread-in",
                strings::NEW_THREAD_IN,
                IconName::SquarePen,
                Run::OpenPage(Page::NewThreadIn),
                &["new thread", "project", "pick", "choose", "select"],
            ));
        }
        let parallel = self.thread().is_some_and(|thread| {
            let project = thread.str("projectId").and_then(|id| self.project(id));
            project.is_some_and(|project| Origin::of(project, thread).is_some())
        });
        if parallel {
            let mut entry = item(
                "action:parallel-worktrees",
                strings::PARALLEL,
                IconName::Layers,
                Run::ParallelWorktrees,
                &[
                    "parallel",
                    "worktree",
                    "worktrees",
                    "sessions",
                    "split",
                    "fan out",
                ],
            );
            entry.description = Some(strings::PARALLEL_DESCRIPTION.to_owned());
            actions.push(entry);
        }
        if let Some(thread) = self.thread() {
            self.thread_actions(thread, &mut actions);
        }
        let mut files = item(
            "action:open-file-picker",
            strings::GO_TO_FILE,
            IconName::FileSearch,
            Run::Search(SearchMode::Files),
            &[
                "go to file",
                "open file",
                "file picker",
                "find file",
                "quick open",
            ],
        );
        files.shortcut = Some("filePicker.toggle");
        actions.push(files);
        let mut contents = item(
            "action:search-project-contents",
            strings::SEARCH_CONTENTS,
            IconName::TextSearch,
            Run::Search(SearchMode::Content),
            &[
                "search project",
                "find in files",
                "grep",
                "content search",
                "text search",
            ],
        );
        contents.shortcut = Some("projectSearch.toggle");
        actions.push(contents);
        actions.push(item(
            "action:new-project",
            strings::NEW_PROJECT,
            IconName::FolderGit2,
            Run::AddProject(Start::New),
            &[
                "new project",
                "create project",
                "empty",
                "repository",
                "repo",
                "git init",
            ],
        ));
        actions.push(item(
            "action:add-project",
            strings::ADD_PROJECT,
            IconName::FolderPlus,
            Run::AddProject(Start::Folder),
            &[
                "open",
                "folder",
                "directory",
                "browse",
                "ssh",
                "remote",
                "machine",
            ],
        ));
        let mut clone = item(
            "action:clone-project",
            strings::CLONE_REPOSITORY,
            IconName::FolderGit2,
            Run::AddProject(Start::Sources),
            &[
                "add project",
                "clone",
                "repository",
                "repo",
                "git",
                "url",
                "environment",
            ],
        );
        clone.terms.extend(HOSTS.iter().flat_map(|host| {
            let label = host.picker_label.to_lowercase();
            let words = label.split(|letter: char| !letter.is_ascii_alphanumeric());
            let words = words.filter(|word| !word.is_empty()).map(str::to_owned);
            words.collect::<Vec<_>>()
        }));
        actions.push(clone);
        actions.push(item(
            "action:pull-requests",
            strings::OPEN_PULL_REQUESTS,
            IconName::GitPullRequest,
            Run::Navigate("/pull-requests".to_owned()),
            &["pull requests", "prs", "review", "merge", "branch"],
        ));
        if self.issues {
            let mut issues = item(
                "action:issues",
                strings::OPEN_ISSUES,
                IconName::CircleDot,
                Run::Navigate("/issues".to_owned()),
                &["issues", "issue", "bugs", "tracker", "github", "triage"],
            );
            issues.shortcut = Some("issues.open");
            actions.push(issues);
        }
        if self.workflows {
            actions.push(item(
                "action:workflows",
                strings::OPEN_WORKFLOWS,
                IconName::Workflow,
                Run::Navigate("/workflows".to_owned()),
                &[
                    "workflows",
                    "workflow",
                    "runs",
                    "automation",
                    "definitions",
                    "schedule",
                ],
            ));
        }
        let mut usage = item(
            "action:usage",
            strings::OPEN_USAGE,
            IconName::ChartNoAxesColumn,
            Run::Navigate("/usage".to_owned()),
            &[
                "usage",
                "use",
                "tokens",
                "cost",
                "spend",
                "limits",
                "stats",
                "analytics",
            ],
        );
        usage.shortcut = Some("usage.open");
        actions.push(usage);
        actions.push(item(
            "action:agents",
            strings::OPEN_AGENTS,
            IconName::Bot,
            Run::Navigate("/agents".to_owned()),
            &["agents", "agent workspace", "team", "ai team"],
        ));
        actions.push(item(
            "action:marketplace",
            strings::OPEN_MARKETPLACE,
            IconName::Store,
            Run::Navigate("/marketplace".to_owned()),
            &[
                "marketplace",
                "store",
                "install",
                "tools",
                "skills",
                "mcp",
                "resources",
            ],
        ));
        actions.push(item(
            "action:settings",
            strings::OPEN_SETTINGS,
            IconName::Settings,
            Run::Navigate("/settings/general".to_owned()),
            &["settings", "preferences", "configuration", "keybindings"],
        ));
        actions.push(item(
            "action:plugins",
            strings::MANAGE_PLUGINS,
            IconName::Puzzle,
            Run::Plugins,
            &["plugins", "extensions", "add-ons", "manage plugins"],
        ));
        if let Some(project) = self.current_project().filter(|it| self.can_pin(it)) {
            let pinned = project.str("pinnedAt").is_some();
            let (title, icon) = if pinned {
                (strings::UNPIN_PROJECT, IconName::PinOff)
            } else {
                (strings::PIN_PROJECT, IconName::Pin)
            };
            actions.push(item(
                "action:project-pin",
                title,
                icon,
                Run::Pin {
                    project_id: project.id().to_owned(),
                    pinned: !pinned,
                },
                &["pin", "unpin", "project"],
            ));
        }
        if let Some(project) = self.current_project() {
            let mut settings = item(
                "action:project-settings",
                strings::PROJECT_SETTINGS,
                IconName::Folder,
                Run::Navigate(format!(
                    "/settings/projects?project={}",
                    encode(project.id())
                )),
                &[
                    "project",
                    "settings",
                    "name",
                    "icon",
                    "scripts",
                    "model",
                    "workspace",
                    "grouping",
                    "checkout",
                    "remove",
                    "t3.json",
                ],
            );
            settings.description = project.str("title").map(str::to_owned);
            actions.push(settings);
        }
        actions
    }

    /// What acts on the thread of the page.
    fn thread_actions(&self, thread: &Row, actions: &mut Vec<Item>) {
        if self.thread_find {
            let mut find = item(
                "find-current-thread",
                strings::FIND_IN_THREAD,
                IconName::TextSearch,
                Run::FindInThread,
                &["find", "search", "messages", "plans"],
            );
            find.shortcut = Some("chat.find");
            actions.push(find);
        }
        let link = ScopedThreadRef {
            environment_id: self.environment_id.to_owned(),
            thread_id: thread.id().to_owned(),
        };
        let reference = match pull_request_url(thread) {
            Some(url) => Some((
                strings::COPY_PR_LINK,
                url.to_owned(),
                url.to_owned(),
                strings::PR_LINK_COPIED,
                ["copy", "pull request", "link", "reference"],
            )),
            None => hosted_thread_link(&link, None).ok().map(|link| {
                (
                    strings::COPY_THREAD,
                    thread.str("title").unwrap_or_default().to_owned(),
                    link,
                    strings::THREAD_COPIED,
                    ["copy", "thread", "thread id", "reference"],
                )
            }),
        };
        if let Some((title, description, text, done, terms)) = reference {
            let mut copy = item(
                "action:copy-thread-reference",
                title,
                IconName::Link,
                Run::Copy { text, done },
                &terms,
            );
            copy.description = Some(description);
            actions.push(copy);
        }
        let mut changes = item(
            "action:open-changes",
            strings::OPEN_CHANGES,
            IconName::FileDiff,
            Run::OpenChanges,
            &[
                "changes",
                "diff",
                "patch",
                "review",
                "working tree",
                "files",
            ],
        );
        changes.shortcut = Some("diff.toggle");
        actions.push(changes);
    }

    /// The first few actions with a row that shows the rest, and the reverse.
    fn previewed_actions(&self, expanded: bool) -> Vec<Item> {
        let mut actions = self.actions();
        actions.sort_by_key(|action| {
            let rank = PRIMARY_ACTIONS.iter().position(|it| *it == action.value);
            rank.unwrap_or(PRIMARY_ACTIONS.len())
        });
        if actions.len() <= ACTION_PREVIEW {
            return actions;
        }
        if expanded {
            actions.push(item(
                "action:fewer-actions",
                strings::FEWER_ACTIONS,
                IconName::ChevronUp,
                Run::ToggleActions,
                &[],
            ));
        } else {
            actions.truncate(ACTION_PREVIEW);
            actions.push(item(
                "action:more-actions",
                strings::MORE_ACTIONS,
                IconName::ChevronDown,
                Run::ToggleActions,
                &[],
            ));
        }
        actions
    }

    /// The projects a new thread can start in.
    fn projects_for_new_thread(&self) -> Vec<Item> {
        self.projects
            .iter()
            .filter(|project| !self.is_scratch(project))
            .map(|project| {
                let title = project.str("title").unwrap_or_default();
                let folder = project.str("workspaceRoot").unwrap_or_default();
                let mut entry = item(
                    &format!("new-thread-in:{}", project.id()),
                    title,
                    IconName::Folder,
                    Run::Navigate(self.new_thread_path(project.id())),
                    &[folder],
                );
                entry.description = Some(folder.to_owned());
                entry
            })
            .collect()
    }

    fn thread_item(&self, thread: &Row) -> Item {
        let title = thread
            .str("title")
            .filter(|title| !title.is_empty())
            .unwrap_or(strings::UNTITLED_THREAD);
        let mut description = Vec::new();
        if let Some(project) = thread.str("projectId").and_then(|id| self.project(id))
            && let Some(name) = project.str("title")
        {
            description.push(name.to_owned());
        }
        if let Some(branch) = thread.str("branch") {
            description.push(format!("#{branch}"));
        }
        if self.open_thread == Some(thread.id()) {
            description.push(strings::CURRENT_THREAD.to_owned());
        }
        let time = ["latestUserMessageAt", "updatedAt", "createdAt"]
            .iter()
            .find_map(|key| thread.str(key))
            .map(|at| relative_time(at, self.now_ms));
        let mut entry = item(
            &format!("thread:{}", thread.id()),
            title,
            IconName::MessageSquare,
            Run::Navigate(format!(
                "/{}/{}",
                self.environment_of(thread.id()),
                thread.id()
            )),
            &[],
        );
        entry.description = (!description.is_empty()).then(|| description.join(" · "));
        entry.time = time;
        entry
    }

    fn subject(&self, thread: &Row) -> ThreadSearchSubject {
        ThreadSearchSubject {
            id: Some(thread.id().to_owned()),
            title: thread.str("title").unwrap_or_default().to_owned(),
            branch: thread.str("branch").map(str::to_owned),
            project_title: thread
                .str("projectId")
                .and_then(|id| self.project(id))
                .and_then(|project| project.str("title"))
                .map(str::to_owned),
            environment_label: self
                .sources
                .and_then(|sources| sources.machine_of(thread.id()))
                .map(str::to_owned),
            pull_requests: pull_requests(thread),
            activity_at: used_at(thread),
            opens: opens(thread),
        }
    }

    fn recent_threads(&self) -> Vec<Item> {
        let mut threads: Vec<(f64, &Row)> = self
            .threads
            .iter()
            .filter(|thread| is_listed(thread) && self.open_thread != Some(thread.id()))
            .map(|thread| {
                let opened = opens(thread).map_or(0.0, |opens| opens.opened_at);
                (used_at(thread).unwrap_or(0.0).max(opened), thread)
            })
            .collect();
        threads.sort_by(|a, b| b.0.total_cmp(&a.0));
        threads
            .into_iter()
            .take(RECENT_THREADS)
            .map(|(_, thread)| self.thread_item(thread))
            .collect()
    }
}

fn used_at(thread: &Row) -> Option<f64> {
    get_thread_sort_timestamp(&sort_input(thread), SidebarThreadSortOrder::UpdatedAt)
        .map(|at| at as f64)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Searched {
    Actions,
    Suggestions,
    Threads,
    Projects,
}

enum Candidate<'a> {
    Named(Item),
    Thread(&'a Row, ThreadSearchSubject),
}

enum Match<'a> {
    Named(SearchTermsMatch),
    Thread(ThreadSearchMatch<'a>),
}

impl Match<'_> {
    fn inner(&self) -> &dyn RankableMatch {
        match self {
            Self::Named(found) => found,
            Self::Thread(found) => found,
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
        self.inner().group_quality()
    }
    fn whole_words(&self) -> Option<bool> {
        self.inner().whole_words()
    }
}

fn search(source: Source<'_>, query: &str, actions_only: bool) -> Vec<Group> {
    let named = |items: Vec<Item>| items.into_iter().map(Candidate::Named).collect();
    let mut groups = vec![SearchGroup {
        group: Searched::Actions,
        items: named(source.actions()),
    }];
    if !actions_only {
        let suggestions = source
            .projects_for_new_thread()
            .into_iter()
            .map(|mut entry| {
                entry.title = strings::NEW_THREAD_IN_PROJECT.replace("{project}", &entry.title);
                entry.terms[0].clone_from(&entry.title);
                entry
            })
            .collect();
        groups.push(SearchGroup {
            group: Searched::Suggestions,
            items: named(suggestions),
        });
        let threads = source
            .threads
            .iter()
            .filter(|thread| is_listed(thread))
            .map(|thread| Candidate::Thread(thread, source.subject(thread)))
            .collect();
        groups.push(SearchGroup {
            group: Searched::Threads,
            items: threads,
        });
        groups.push(SearchGroup {
            group: Searched::Projects,
            items: named(source.projects_for_new_thread()),
        });
    }

    let now = source.now_ms as f64;
    let ranked = rank_search_groups(&groups, |candidate, typos, _| match candidate {
        Candidate::Named(entry) => score_search_terms(query, &entry.terms, typos).map(Match::Named),
        Candidate::Thread(_, subject) => {
            let options = ThreadSearchOptions { typos, picks: true };
            score_thread_search(query, subject, now, options).map(Match::Thread)
        }
    });
    let threads_match = ranked
        .iter()
        .any(|group| *group.group == Searched::Threads && !group.ranked.is_empty());
    ranked
        .into_iter()
        .filter_map(|group| {
            let (label, limit) = match group.group {
                Searched::Actions => (strings::ACTIONS, usize::MAX),
                Searched::Suggestions => (strings::SUGGESTIONS, PALETTE_SECONDARY_LIMIT),
                Searched::Threads => (strings::THREADS, PALETTE_THREAD_LIMIT),
                Searched::Projects => (strings::PROJECTS, usize::MAX),
            };
            // Threads are what most searches are for, so the rest stays short beside them.
            let limit = if threads_match && *group.group != Searched::Threads {
                limit.min(PALETTE_SECONDARY_LIMIT)
            } else {
                limit
            };
            let mut found: Vec<&Candidate<'_>> =
                group.ranked.into_iter().map(|found| found.item).collect();
            // The open thread comes last: it is the one the search is leaving.
            found.sort_by_key(|candidate| {
                matches!(candidate, Candidate::Thread(thread, _)
                    if source.open_thread == Some(thread.id()))
            });
            let items: Vec<Item> = found
                .into_iter()
                .take(limit)
                .map(|candidate| match candidate {
                    Candidate::Named(entry) => entry.clone(),
                    Candidate::Thread(thread, _) => source.thread_item(thread),
                })
                .collect();
            (!items.is_empty()).then_some(Group { label, items })
        })
        .collect()
}

/// The groups shown for what was typed. A leading `>` searches the actions only.
pub fn groups(source: Source<'_>, page: Page, typed: &str, expanded: bool) -> Vec<Group> {
    let actions_only = page == Page::Root && typed.trim_start().starts_with('>');
    let typed = typed.trim_start();
    let typed = if actions_only { &typed[1..] } else { typed };
    let query = fold_search_query(typed);
    let group = |label, items: Vec<Item>| (!items.is_empty()).then_some(Group { label, items });

    if page == Page::NewThreadIn {
        let mut projects = source.projects_for_new_thread();
        if source.scratch_root.is_some() {
            projects.push(item(
                "new-thread-in:no-project",
                strings::NO_PROJECT,
                IconName::MessageSquareDashed,
                Run::StartScratch,
                &["no project", "without project", "none"],
            ));
        }
        if !query.is_empty() {
            projects.retain(|entry| score_search_terms(&query, &entry.terms, true).is_some());
        }
        return group(strings::PROJECTS, projects).into_iter().collect();
    }
    if query.is_empty() {
        if actions_only {
            return group(strings::ACTIONS, source.actions())
                .into_iter()
                .collect();
        }
        return [
            group(strings::ACTIONS, source.previewed_actions(expanded)),
            group(strings::RECENT_THREADS, source.recent_threads()),
        ]
        .into_iter()
        .flatten()
        .collect();
    }
    search(source, &query, actions_only)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
