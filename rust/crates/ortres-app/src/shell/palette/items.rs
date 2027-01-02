//! What the palette lists: actions, threads and projects made from the server's rows, grouped
//! and ranked as `CommandPalette.logic.ts` does it.

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use ortres_client::store::Row;
use ortres_client::thread_sort::{SidebarThreadSortOrder, get_thread_sort_timestamp};
use ortres_shared::palette_search::{
    MessageSearchHit, PALETTE_MESSAGE_LIMIT, PALETTE_SECONDARY_LIMIT, PALETTE_THREAD_LIMIT,
    RankMessageOptions, RankableMatch, SearchGroup, SearchRange, SearchTermsMatch,
    ThreadSearchMatch, ThreadSearchOptions, ThreadSearchSubject, find_search_token_ranges,
    fold_search_query, rank_message_matches, rank_search_groups, score_search_terms,
    score_thread_search, thread_recent_use,
};
use ortres_shared::thread_links::{ScopedThreadRef, hosted_thread_link};
use serde_json::Value;

use super::found::{Conversation, Themes};
use super::strings;
use crate::screens::add_project::Start;
use crate::screens::add_project::model::HOSTS;
use crate::screens::pull_requests::detail::model::relative_time;
use crate::screens::search::SearchMode;
use crate::screens::worktrees::rules::Origin;
use crate::shell::settings_nav::model as settings;
use crate::shell::sidebar::encode;
use crate::shell::sidebar::merge::Sources;
use crate::shell::sidebar::model::{
    has_unseen_completion, is_listed, row_status, snoozed_until, sort_input,
};
use crate::shell::sidebar::search::{opens, pull_requests};
use crate::shell::sidebar::{Tone, instance_name, status_label};

/// `RECENT_THREAD_LIMIT`.
const RECENT_THREADS: usize = 12;
/// `ACTION_PREVIEW_LIMIT`.
const ACTION_PREVIEW: usize = 6;
/// `RECENT_TEAM_LIMIT` and `RECENT_AGENT_LIMIT`.
const RECENT_TEAMS: usize = 3;
const RECENT_AGENTS: usize = 5;
/// `WORKSPACE_PREVIEW_LIMIT`: teams or agents before "Show all".
const WORKSPACE_PREVIEW: usize = 5;
/// The projects that have a number shortcut.
const NUMBERED: [&str; 9] = [
    "thread.jump.1",
    "thread.jump.2",
    "thread.jump.3",
    "thread.jump.4",
    "thread.jump.5",
    "thread.jump.6",
    "thread.jump.7",
    "thread.jump.8",
    "thread.jump.9",
];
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
    /// Every team and agent, the last used first.
    pub conversations: &'a [Conversation],
    pub themes: &'a Themes,
    /// The agent profiles a thread can start as.
    pub profiles: &'a [Value],
    pub settings: settings::Availability,
    /// A connected machine runs threads without a project.
    pub without_project: bool,
    /// Links to what is written and not sent: plain, and with the repository and the model.
    pub prompt_links: (Option<&'a str>, Option<&'a str>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Root,
    NewThreadIn,
    Profiles,
    Themes,
    Appearance,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Run {
    /// The plugin manager.
    Plugins,
    Navigate(String),
    OpenThread {
        path: String,
        thread: String,
        /// When the thread last changed; `None` for a server that does not track visits.
        updated_at: Option<String>,
    },
    /// A team or an agent on the Agents page of its project.
    OpenConversation {
        project: String,
        path: String,
    },
    OpenPage(Page),
    WithoutProject,
    /// A new thread at the address, as the profile.
    AsProfile {
        path: String,
        project: String,
        profile: Value,
    },
    /// `None` is the standard look.
    Theme(Option<String>),
    Look(usize),
    ThemeEditor,
    Reload,
    RestartSession {
        thread: String,
        instance: Option<String>,
        folder: Option<String>,
    },
    LinkPullRequest {
        thread: String,
        identity: Option<Value>,
    },
    LinkedItems,
    Command(&'static str),
    ShowAll,
    ParallelWorktrees,
    ToggleActions,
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
        updated_at: Option<String>,
        query: String,
        entry: Option<String>,
    },
    OpenChanges,
    Search(SearchMode),
    /// Puts a remembered query back in the search field.
    RecentSearch(String),
    ClearRecentSearches,
    AddProject(Start),
}

/// The queries that led to a thread before, then the way to clear them.
pub fn recent_searches(recent: &[String]) -> Group {
    let mut items: Vec<Item> = recent
        .iter()
        .map(|query| {
            item(
                &format!("recent:{query}"),
                query,
                IconName::Clock,
                Run::RecentSearch(query.clone()),
                &["recent", "search"],
            )
        })
        .collect();
    items.push(item(
        "action:clear-recent-searches",
        strings::CLEAR_RECENT_SEARCHES,
        IconName::Trash,
        Run::ClearRecentSearches,
        &["clear", "recent", "searches"],
    ));
    Group {
        label: strings::RECENT_SEARCHES,
        items,
    }
}

/// A line under the title with the matched words lit.
#[derive(Clone, Debug, PartialEq)]
pub struct Excerpt {
    /// What the text is, such as "Branch".
    pub label: Option<String>,
    pub text: String,
    pub ranges: Vec<SearchRange>,
}

/// What stands for the row in place of its icon.
#[derive(Clone, Debug, PartialEq)]
pub enum Face {
    Emoji(String),
    Agent {
        color: String,
        avatar: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub value: String,
    pub title: String,
    pub description: Option<String>,
    /// Shown in place of the description.
    pub excerpt: Option<Excerpt>,
    /// The project and machine, beside the title of a row with an excerpt.
    pub context: Option<String>,
    pub status: Option<(String, Tone)>,
    /// A short word at the end, such as "Current" or a number.
    pub tail: Option<String>,
    pub time: Option<String>,
    pub face: Option<Face>,
    /// The project that the row can pin, and whether it is pinned.
    pub pin: Option<(String, bool)>,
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

/// A match of `orchestration.searchThreads`.
struct Hit<'a>(&'a Value);

impl Hit<'_> {
    fn text(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.as_str()
    }
}

impl MessageSearchHit for Hit<'_> {
    fn quality(&self) -> Option<f64> {
        self.0.get("quality")?.as_f64()
    }
    fn hits(&self) -> Option<f64> {
        self.0.get("hits")?.as_f64()
    }
    fn message_created_at(&self) -> Option<&str> {
        self.text("messageCreatedAt")
    }
}

/// The threads whose messages the server matched, without those found by their title.
pub fn message_group(
    source: Source<'_>,
    query: &str,
    matches: &[Value],
    listed: &[Group],
) -> Option<Group> {
    let hits: Vec<Hit<'_>> = matches.iter().map(Hit).collect();
    let mut subjects: HashMap<&str, (&Row, ThreadSearchSubject)> = HashMap::new();
    for found in matches {
        let Some(id) = found.get("threadId").and_then(Value::as_str) else {
            continue;
        };
        let value = format!("thread:{id}");
        let mut shown = listed.iter().flat_map(|group| &group.items);
        let mut threads = source.threads.iter();
        if !shown.any(|item| item.value == value)
            && let Some(thread) = threads.find(|it| it.id() == id && is_listed(it))
        {
            subjects.insert(id, (thread, source.subject(thread)));
        }
    }
    let options = RankMessageOptions {
        picks: true,
        without_title_matches: true,
    };
    let now = source.now_ms as f64;
    let ranked = rank_message_matches(
        &hits,
        |hit| Some(&subjects.get(hit.text("threadId")?)?.1),
        &fold_search_query(query),
        now,
        options,
    );
    let mut items: Vec<Item> = Vec::new();
    for hit in ranked {
        let Some((id, (thread, subject))) = hit
            .text("threadId")
            .and_then(|id| Some((id, subjects.get(id)?)))
        else {
            continue;
        };
        let mut entry = source.thread_item(thread);
        if items.iter().any(|item| item.value == entry.value) {
            continue;
        }
        let snippet = hit.text("snippet").unwrap_or_default();
        entry.description = None;
        entry.context = context_of(subject, None);
        entry.excerpt = Some(Excerpt {
            label: None,
            text: snippet.to_owned(),
            ranges: find_search_token_ranges(snippet, query),
        });
        if let Run::OpenThread {
            path, updated_at, ..
        } = entry.run
        {
            entry.run = Run::FindMessage {
                path,
                thread: id.to_owned(),
                updated_at,
                query: matched_text(query, snippet),
                entry: hit.text("messageId").map(str::to_owned),
            };
        }
        if let Some(at) = hit.message_created_at() {
            entry.time = Some(relative_time(at, source.now_ms));
        }
        items.push(entry);
        if items.len() == PALETTE_MESSAGE_LIMIT {
            break;
        }
    }
    (!items.is_empty()).then_some(Group {
        label: strings::IN_MESSAGES,
        items,
    })
}

/// The project and machine of a row whose second line says something else.
fn context_of(subject: &ThreadSearchSubject, said: Option<&str>) -> Option<String> {
    let parts = [&subject.project_title, &subject.environment_label];
    let parts: Vec<&str> = parts
        .into_iter()
        .filter_map(|part| part.as_deref())
        .filter(|part| !part.is_empty() && Some(*part) != said)
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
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
        excerpt: None,
        context: None,
        status: None,
        tail: None,
        time: None,
        face: None,
        pin: None,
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
            self.agent_actions(title, &mut actions);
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
        if self.without_project {
            let mut entry = item(
                "action:new-thread-without-project",
                strings::WITHOUT_PROJECT,
                IconName::MessageSquareDashed,
                Run::WithoutProject,
                &[
                    "new thread",
                    "no project",
                    "without project",
                    "none",
                    "chat",
                ],
            );
            entry.shortcut = Some("chat.newWithoutProject");
            actions.push(entry);
        }
        let mut reload = item(
            "action:reload-window",
            strings::RELOAD_WINDOW,
            IconName::RotateCw,
            Run::Reload,
            &["reload", "window", "refresh", "restart", "app"],
        );
        reload.description = Some(strings::RELOAD_DESCRIPTION.to_owned());
        actions.push(reload);
        self.written_actions(&mut actions);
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
            Run::AddProject(Start::Machine),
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
        self.look_actions(&mut actions);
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
        if self.open_thread.is_some() {
            for (title, command) in [
                (strings::FOCUS_NEXT, "workspace.focusNext"),
                (strings::FOCUS_PREVIOUS, "workspace.focusPrevious"),
            ] {
                let mut entry = item(
                    &format!("action:{command}"),
                    title,
                    IconName::Monitor,
                    Run::Command(command),
                    &["accessibility", "navigation", "focus", "F6"],
                );
                entry.shortcut = Some(command);
                actions.push(entry);
            }
        }
        actions.push(item(
            "action:use-local-model",
            strings::LOCAL_MODEL,
            IconName::Cpu,
            Run::Navigate("/settings/inference".to_owned()),
            &[
                "local",
                "model",
                "gpu",
                "inference",
                "ollama",
                "lm studio",
                "llama.cpp",
                "vllm",
                "sglang",
                "server",
                "offline",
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

    /// Making agents and teams, and starting a thread as an agent profile.
    fn agent_actions(&self, project: &str, actions: &mut Vec<Item>) {
        actions.push(item(
            "action:create-agent",
            strings::CREATE_AGENT,
            IconName::Bot,
            Run::Navigate("/agents/new?type=agent".to_owned()),
            &["create", "agent", "new agent", "specialist"],
        ));
        actions.push(item(
            "action:create-team",
            strings::CREATE_TEAM,
            IconName::Users,
            Run::Navigate("/agents/new?type=team".to_owned()),
            &["create", "team", "new team", "agents"],
        ));
        actions.push(item(
            "action:browse-agent-templates",
            strings::BROWSE_TEMPLATES,
            IconName::Store,
            Run::Navigate("/agents/new?type=team&template=software-dev".to_owned()),
            &["create", "browse", "templates", "template", "team"],
        ));
        if !self.profiles.is_empty() {
            let mut entry = item(
                "action:new-thread-as-profile",
                strings::AS_PROFILE,
                IconName::Bot,
                Run::OpenPage(Page::Profiles),
                &["new thread", "agent profile", "profile", "persona", "agent"],
            );
            entry.description = Some(project.to_owned());
            actions.push(entry);
        }
    }

    fn look_actions(&self, actions: &mut Vec<Item>) {
        let mut theme = item(
            "action:change-theme",
            strings::CHANGE_THEME,
            IconName::Palette,
            Run::OpenPage(Page::Themes),
            &["appearance", "colors", "palette"],
        );
        theme.shortcut = Some("theme.select");
        let mut look = item(
            "action:change-appearance",
            strings::CHANGE_APPEARANCE,
            IconName::Monitor,
            Run::OpenPage(Page::Appearance),
            &["light", "dark", "oled", "system", "mode", "toggle"],
        );
        look.shortcut = Some("appearance.cycle");
        let mut editor = item(
            "action:theme-editor",
            strings::THEME_EDITOR,
            IconName::Palette,
            Run::ThemeEditor,
            &["theme", "appearance", "colors", "palette", "customize"],
        );
        editor.shortcut = Some("themeEditor.toggle");
        actions.extend([theme, look, editor]);
    }

    fn profile_items(&self) -> Vec<Item> {
        let Some(project) = self.current_project() else {
            return Vec::new();
        };
        let path = self.new_thread_path(project.id());
        let text = |profile: &Value, key: &str| {
            let text = profile[key].as_str().filter(|text| !text.is_empty());
            text.map(str::to_owned)
        };
        let profiles = self.profiles.iter().map(|profile| {
            let description = text(profile, "description");
            let id = text(profile, "id").unwrap_or_default();
            let mut entry = item(
                &format!("new-thread-as-profile:{id}"),
                &text(profile, "name").unwrap_or_default(),
                IconName::Bot,
                Run::AsProfile {
                    path: path.clone(),
                    project: project.id().to_owned(),
                    profile: profile.clone(),
                },
                &[description.as_deref().unwrap_or_default()],
            );
            entry.description = description;
            entry.face = text(profile, "icon").map(Face::Emoji);
            entry
        });
        profiles.collect()
    }

    fn theme_items(&self) -> Vec<Item> {
        let themes = self.themes.offered.iter().map(|theme| {
            let mut entry = item(
                &format!("theme:{}", theme.id.as_deref().unwrap_or("standard")),
                &theme.label,
                IconName::Palette,
                Run::Theme(theme.id.clone()),
                &["theme", "appearance"],
            );
            entry.description = theme.only.map(str::to_owned);
            entry.tail = theme.current.then(|| strings::CURRENT.to_owned());
            entry
        });
        themes.collect()
    }

    fn look_items(&self) -> Vec<Item> {
        let icons = [
            IconName::Monitor,
            IconName::Sun,
            IconName::Moon,
            IconName::MoonStar,
        ];
        let looks = self.themes.looks.iter().zip(icons).enumerate();
        let looks = looks.map(|(index, (label, icon))| {
            let mut entry = item(
                &format!("appearance:{label}"),
                label,
                icon,
                Run::Look(index),
                &["appearance", "mode"],
            );
            entry.tail = (self.themes.look == index).then(|| strings::CURRENT.to_owned());
            entry
        });
        looks.collect()
    }

    fn page_items(&self, page: Page) -> Vec<Item> {
        match page {
            Page::Root => Vec::new(),
            Page::NewThreadIn => self.new_thread_items(),
            Page::Profiles => self.profile_items(),
            Page::Themes => self.theme_items(),
            Page::Appearance => self.look_items(),
        }
    }

    /// `buildNestedSearchItems`: what the lists inside the palette hold, each as one row.
    fn suggestions(&self, query: &str) -> Vec<Item> {
        let mut found = Vec::new();
        for (page, title) in [
            (Page::NewThreadIn, strings::NEW_THREAD_IN),
            (Page::Profiles, strings::AS_PROFILE),
            (Page::Themes, strings::CHANGE_THEME),
            (Page::Appearance, strings::CHANGE_APPEARANCE),
        ] {
            let stem = title.trim_end_matches('.');
            // A query that only names the list wants the row of the list itself.
            if fold_search_query(stem).starts_with(query) {
                continue;
            }
            let prefix = if stem == title {
                format!("{stem}: ")
            } else {
                format!("{stem} ")
            };
            found.extend(self.page_items(page).into_iter().map(|mut entry| {
                entry.title = format!("{prefix}{}", entry.title);
                entry.terms = vec![entry.title.clone()];
                entry
            }));
        }
        let current = self.current_project().and_then(|it| it.str("title"));
        let listed = current.map(|it| strings::NEW_THREAD_IN_PROJECT.replace("{project}", it));
        found.retain(|entry| Some(&entry.title) != listed.as_ref());
        found
    }

    fn conversation_items(&self, team: bool) -> impl Iterator<Item = Item> + use<'a> {
        let held = self
            .conversations
            .iter()
            .filter(move |it| it.is_team == team);
        held.map(|held| {
            let hidden: Vec<&str> = held.terms.iter().map(String::as_str).collect();
            let kind = if held.is_team { "team" } else { "agent" };
            let mut entry = item(
                &format!("workspace-{kind}:{}:{}", held.project, held.id),
                &held.name,
                if held.is_team {
                    IconName::Users
                } else {
                    IconName::Bot
                },
                Run::OpenConversation {
                    project: held.project.clone(),
                    path: format!("/agents?{kind}={}", encode(&held.id)),
                },
                &hidden,
            );
            entry.description = Some(held.description.clone());
            entry.face.clone_from(&held.face);
            entry
        })
    }

    /// Finding in the thread, and sharing what is written and not sent.
    fn written_actions(&self, actions: &mut Vec<Item>) {
        if self.thread_find && self.thread().is_some() {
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
        for (value, title, link) in [
            (
                "action:copy-prompt-link",
                strings::COPY_PROMPT_LINK,
                self.prompt_links.0,
            ),
            (
                "action:copy-prompt-link-with-context",
                strings::COPY_PROMPT_LINK_WITH_CONTEXT,
                self.prompt_links.1,
            ),
        ] {
            let Some(link) = link else { continue };
            let run = Run::Copy {
                text: link.to_owned(),
                done: strings::PROMPT_LINK_COPIED,
            };
            let hidden = ["copy", "share", "prompt", "link", "repository", "model"];
            actions.push(item(value, title, IconName::Link, run, &hidden));
        }
    }

    /// The copy run of a highlighted thread row: its hosted thread link.
    pub(super) fn highlighted_thread_copy(item: &Item) -> Option<Run> {
        let (path, thread_id) = match &item.run {
            Run::OpenThread { path, thread, .. } | Run::FindMessage { path, thread, .. } => {
                (path, thread)
            }
            _ => return None,
        };
        let environment_id = path
            .trim_start_matches('/')
            .split('/')
            .next()
            .filter(|id| !id.is_empty())?;
        let link = ScopedThreadRef {
            environment_id: environment_id.to_owned(),
            thread_id: thread_id.clone(),
        };
        let text = hosted_thread_link(&link, None).ok()?;
        Some(Run::Copy {
            text,
            done: strings::THREAD_COPIED,
        })
    }

    /// What acts on the thread of the page.
    fn thread_actions(&self, thread: &Row, actions: &mut Vec<Item>) {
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
            copy.shortcut = Some("thread.copyReference");
            actions.push(copy);
        }
        let project = thread.str("projectId").and_then(|id| self.project(id));
        let identity = project.and_then(|project| project.get("repositoryIdentity"));
        actions.push(item(
            "action:link-pull-request",
            strings::LINK_PULL_REQUEST,
            IconName::GitPullRequestArrow,
            Run::LinkPullRequest {
                thread: thread.id().to_owned(),
                identity: identity.filter(|it| it.is_object()).cloned(),
            },
            &["link", "pull request", "pr", "attach", "stack"],
        ));
        let links = |key: &str| thread.get(key).and_then(Value::as_array);
        let dismissed = |link: &Value| link["source"] == "stack-dismissed";
        if links("pullRequests").is_some_and(|links| !links.iter().all(dismissed))
            || links("issues").is_some_and(|links| !links.is_empty())
        {
            actions.push(item(
                "action:open-thread-pull-requests",
                strings::LINKED_ITEMS,
                IconName::GitPullRequestArrow,
                Run::LinkedItems,
                &["pull requests", "issues", "linked", "stack", "prs"],
            ));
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
        let instance = thread
            .value()
            .pointer("/runtime/providerInstanceId")
            .or_else(|| thread.value().pointer("/modelSelection/instanceId"));
        let folder = thread.str("worktreePath");
        actions.push(item(
            "action:restart-agent-session",
            strings::RESTART_SESSION,
            IconName::RotateCcw,
            Run::RestartSession {
                thread: thread.id().to_owned(),
                instance: instance.and_then(Value::as_str).map(str::to_owned),
                folder: folder
                    .or_else(|| project?.str("workspaceRoot"))
                    .map(str::to_owned),
            },
            &[
                "restart", "reset", "reload", "agent", "session", "skills", "plugins", "mcp",
            ],
        ));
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

    /// Each project with `run` for picking it.
    fn project_items(&self, prefix: &str, run: impl Fn(&Row) -> Run) -> Vec<Item> {
        let projects = self.projects.iter();
        let projects = projects
            .filter(|project| !self.is_scratch(project) && project.str("archivedAt").is_none());
        projects
            .map(|project| {
                let title = project.str("title").unwrap_or_default();
                let folder = project.str("workspaceRoot").unwrap_or_default();
                let mut entry = item(
                    &format!("{prefix}:{}", project.id()),
                    title,
                    IconName::Folder,
                    run(project),
                    &[folder],
                );
                entry.description = Some(folder.to_owned());
                entry.pin = self.can_pin(project).then(|| {
                    let pinned = project.str("pinnedAt").is_some();
                    (project.id().to_owned(), pinned)
                });
                entry
            })
            .collect()
    }

    /// The list of "New thread in...".
    fn new_thread_items(&self) -> Vec<Item> {
        let current = self.thread().and(self.current_project()).map(Row::id);
        let mut items = self.project_items("new-thread-in", |project| {
            Run::Navigate(self.new_thread_path(project.id()))
        });
        for (entry, shortcut) in items.iter_mut().zip(NUMBERED) {
            entry.shortcut = Some(shortcut);
        }
        let is_current = |entry: &Item| {
            let id = entry.value.strip_prefix("new-thread-in:");
            current.is_some() && id == current
        };
        for entry in &mut items {
            entry.tail = is_current(entry).then(|| strings::CURRENT.to_owned());
        }
        if self.without_project {
            // `newThreadNoProjectIndex`: after the pinned projects and the first other one.
            let pinned = |entry: &Item| entry.pin.as_ref().is_some_and(|(_, pinned)| *pinned);
            let at = items.iter().position(|entry| !pinned(entry));
            let at = at.map_or(items.len(), |at| at + 1);
            let mut entry = item(
                "new-thread-in:none",
                strings::NO_PROJECT,
                IconName::MessageSquareDashed,
                Run::WithoutProject,
                &["no project", "without project", "none"],
            );
            entry.shortcut = Some("chat.newWithoutProject");
            items.insert(at, entry);
        }
        items.push(item(
            "action:new-thread-add-project",
            strings::ADD_FROM_FOLDER,
            IconName::FolderPlus,
            Run::AddProject(Start::Machine),
            &[
                "add project",
                "folder",
                "directory",
                "browse",
                "new project",
            ],
        ));
        items
    }

    /// Opens the thread of `project` that was used last, else a new one.
    fn latest_thread(&self, project: &Row) -> Run {
        let is_open = |thread: &&Row| {
            is_listed(thread)
                && thread.str("projectId") == Some(project.id())
                && thread.str("settledOverride") != Some("settled")
                && snoozed_until(thread, None, self.now_ms).is_none()
        };
        let threads = self.threads.iter().filter(is_open);
        let used = |thread: &&Row| used_at(thread).unwrap_or_default();
        threads
            .max_by(|a, b| used(a).total_cmp(&used(b)))
            .map_or_else(
                || Run::Navigate(self.new_thread_path(project.id())),
                |thread| self.open(thread),
            )
    }

    fn open(&self, thread: &Row) -> Run {
        let tracks = thread.get("lastVisitedAt").is_some();
        Run::OpenThread {
            path: format!("/{}/{}", self.environment_of(thread.id()), thread.id()),
            thread: thread.id().to_owned(),
            updated_at: thread
                .str("updatedAt")
                .filter(|_| tracks)
                .map(str::to_owned),
        }
    }

    /// The name of the provider that runs the thread.
    fn provider_of(&self, thread: &Row) -> Option<String> {
        let id = thread
            .value()
            .pointer("/runtime/providerInstanceId")
            .or_else(|| thread.value().pointer("/modelSelection/instanceId"))?
            .as_str()?;
        let config = self.sources?.config_of(thread.id())?;
        let mut providers = config.get("providers")?.as_array()?.iter();
        providers
            .find(|provider| provider["instanceId"] == id)
            .and_then(instance_name)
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
        let machine = self.sources.and_then(|it| it.machine_of(thread.id()));
        description.extend(machine.map(str::to_owned));
        description.extend(self.provider_of(thread));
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
            self.open(thread),
            &[],
        );
        entry.status = status_label(row_status(thread, None), has_unseen_completion(thread));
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
            .map(|thread| (thread_recent_use(&self.subject(thread)), thread))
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
    Teams,
    Agents,
    Threads,
    Projects,
    Settings,
}

enum Candidate<'a> {
    Named(Item),
    Setting(&'static Value),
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

/// A row listed last in its group does not decide where the group stands.
fn demoted(found: SearchTermsMatch, is_secondary: bool) -> SearchTermsMatch {
    SearchTermsMatch {
        group_quality: if is_secondary {
            Some(0.0)
        } else {
            found.group_quality
        },
        ..found
    }
}

fn setting_item(setting: &Value) -> Item {
    let text = |key: &str| setting[key].as_str().unwrap_or_default();
    let (id, path) = (text("id"), text("to"));
    let target = setting["targetId"].as_str().unwrap_or(id);
    let mut entry = item(
        &format!("setting:{id}"),
        text("title"),
        IconName::Settings,
        Run::Navigate(format!("{path}#{target}")),
        &[],
    );
    let section = settings::label(path).unwrap_or_default();
    entry.description = Some(strings::SETTING_IN.replace("{section}", section));
    entry
}

/// A thread found by something else than its title says by what.
fn found_thread(
    source: Source<'_>,
    thread: &Row,
    subject: &ThreadSearchSubject,
    found: &ThreadSearchMatch<'_>,
    query: &str,
) -> Item {
    let mut entry = source.thread_item(thread);
    if let Some(hint) = found.explain.as_ref().and_then(|explain| explain.hint()) {
        entry.context = context_of(subject, Some(&hint.text));
        entry.excerpt = Some(Excerpt {
            label: Some(hint.label),
            text: hint.text,
            ranges: hint.ranges,
        });
    }
    let typed = query.trim_start_matches('#');
    if !typed.is_empty() && typed.chars().all(|it| it.is_ascii_digit()) {
        let numbers = subject.pull_requests.iter().map(|it| it.number.to_string());
        let mut numbers = numbers.filter(|number| number.starts_with(typed));
        entry.tail = numbers.next().map(|number| format!("#{number}"));
    }
    entry
}

fn search(
    source: Source<'_>,
    query: &str,
    actions_only: bool,
    all_conversations: bool,
) -> Vec<Group> {
    let named = |items: Vec<Item>| items.into_iter().map(Candidate::Named).collect();
    let mut groups = vec![SearchGroup {
        group: Searched::Actions,
        items: named(source.actions()),
    }];
    if !actions_only {
        groups.push(SearchGroup {
            group: Searched::Suggestions,
            items: named(source.suggestions(query)),
        });
        for (group, team) in [(Searched::Teams, true), (Searched::Agents, false)] {
            groups.push(SearchGroup {
                group,
                items: named(source.conversation_items(team).collect()),
            });
        }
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
            items: named(source.project_items("project", |it| source.latest_thread(it))),
        });
        groups.push(SearchGroup {
            group: Searched::Settings,
            items: settings::offered(source.settings)
                .map(Candidate::Setting)
                .collect(),
        });
    }

    let now = source.now_ms as f64;
    let ranked = rank_search_groups(&groups, |candidate, typos, _| match candidate {
        Candidate::Named(entry) => score_search_terms(query, &entry.terms, typos).map(Match::Named),
        Candidate::Setting(setting) => {
            let found = score_search_terms(query, &settings::terms(setting), typos)?;
            Some(Match::Named(demoted(found, setting["secondary"] == true)))
        }
        Candidate::Thread(thread, subject) => {
            let options = ThreadSearchOptions { typos, picks: true };
            let mut found = score_thread_search(query, subject, now, options)?;
            if source.open_thread == Some(thread.id()) {
                found.group_quality = 0.0;
            }
            Some(Match::Thread(found))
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
                Searched::Teams => (strings::TEAMS, usize::MAX),
                Searched::Agents => (strings::AGENTS, usize::MAX),
                Searched::Threads => (strings::THREADS, PALETTE_THREAD_LIMIT),
                Searched::Projects => (strings::PROJECTS, usize::MAX),
                Searched::Settings => (strings::SETTINGS, usize::MAX),
            };
            // Threads are what most searches are for, so the rest stays short beside them.
            let folds = matches!(group.group, Searched::Teams | Searched::Agents);
            let limit = if threads_match && !folds && *group.group != Searched::Threads {
                limit.min(PALETTE_SECONDARY_LIMIT)
            } else {
                limit
            };
            let mut found = group.ranked;
            // The open thread comes last: it is the one the search is leaving.
            found.sort_by_key(|found| match found.item {
                Candidate::Thread(thread, _) => source.open_thread == Some(thread.id()),
                Candidate::Setting(setting) => setting["secondary"] == true,
                Candidate::Named(_) => false,
            });
            let mut items: Vec<Item> = found
                .into_iter()
                .take(limit)
                .map(|found| match (found.item, &found.r#match) {
                    (Candidate::Thread(thread, subject), Match::Thread(matched)) => {
                        found_thread(source, thread, subject, matched, query)
                    }
                    (Candidate::Thread(thread, _), _) => source.thread_item(thread),
                    (Candidate::Setting(setting), _) => setting_item(setting),
                    (Candidate::Named(entry), _) => entry.clone(),
                })
                .collect();
            if folds && !all_conversations && items.len() > WORKSPACE_PREVIEW {
                let title = strings::SHOW_ALL.replace("{count}", &items.len().to_string());
                items.truncate(WORKSPACE_PREVIEW);
                let value = format!("workspace-show-all:{label}");
                items.push(item(
                    &value,
                    &title,
                    IconName::ChevronDown,
                    Run::ShowAll,
                    &[],
                ));
            }
            (!items.is_empty()).then_some(Group { label, items })
        })
        .collect()
}

/// What the user unfolded in the palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Unfolded {
    pub actions: bool,
    pub conversations: bool,
}

/// The groups shown for what was typed. A leading `>` searches the actions only.
pub fn groups(source: Source<'_>, page: Page, typed: &str, unfolded: Unfolded) -> Vec<Group> {
    let actions_only = page == Page::Root && typed.trim_start().starts_with('>');
    let typed = typed.trim_start();
    let typed = if actions_only { &typed[1..] } else { typed };
    let query = fold_search_query(typed);
    let group = |label, items: Vec<Item>| (!items.is_empty()).then_some(Group { label, items });

    if page != Page::Root {
        let mut items = source.page_items(page);
        if !query.is_empty() {
            items.retain(|entry| score_search_terms(&query, &entry.terms, true).is_some());
            // The numbers go to the projects as they are shown.
            if page == Page::NewThreadIn {
                let mut numbers = NUMBERED.into_iter();
                for entry in &mut items {
                    if matches!(entry.run, Run::Navigate(_)) {
                        entry.shortcut = numbers.next();
                    }
                }
            }
        }
        let label = match page {
            Page::Root | Page::NewThreadIn => strings::PROJECTS,
            Page::Profiles => strings::PROFILES,
            Page::Themes => strings::CHANGE_THEME,
            Page::Appearance => strings::CHANGE_APPEARANCE,
        };
        // What the list does not have is looked for everywhere.
        if !items.is_empty() || query.is_empty() {
            return group(label, items).into_iter().collect();
        }
    }
    if query.is_empty() {
        if actions_only {
            return group(strings::ACTIONS, source.actions())
                .into_iter()
                .collect();
        }
        let recent = |team, limit| source.conversation_items(team).take(limit).collect();
        return [
            group(strings::ACTIONS, source.previewed_actions(unfolded.actions)),
            group(strings::RECENT_THREADS, source.recent_threads()),
            group(strings::TEAMS, recent(true, RECENT_TEAMS)),
            group(strings::AGENTS, recent(false, RECENT_AGENTS)),
        ]
        .into_iter()
        .flatten()
        .collect();
    }
    search(source, &query, actions_only, unfolded.conversations)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
