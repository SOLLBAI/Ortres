//! Folds steps of work that follow each other into one line, from `deriveMessagesTimelineRows`
//! in `MessagesTimeline.logic.ts` and `summarizeToolGroup` in `work-log/presentation.ts` of the
//! web app.

use std::collections::{HashMap, HashSet};

use ortres_client::store::{Row, ThreadProjection, VisibleRow};
use ortres_client::timeline::{Activity, EntryState};

use super::activity::fill;
use super::icon::Icon;
use super::labels::{self, Action, Tool};
use super::live_thought;
use super::subagents::{self, Agent, AgentGroup};
use super::summary::{self, Call};
use crate::screens::thread::timeline::words::{I18n, msg};

/// How many steps of a running turn stay out of the line for earlier ones.
const LIVE_STEPS: usize = 5;
const ENTRY: &str = "work-entry:";

/// The line that stands for a group; a click opens it.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub key: String,
    pub label: String,
    pub icon: Icon,
    pub failed: bool,
    pub expanded: bool,
    /// Ends a working timeline, so it shows what the agent does now.
    pub tail: bool,
    /// What the agent thought last, above what it does now.
    pub thought: Option<String>,
}

/// How one step shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Step {
    /// Stands before the step, hidden or not.
    pub group: Option<Group>,
    pub hidden: bool,
    /// The only step between two messages has other words.
    pub alone: bool,
    /// The reader opened its details.
    pub open: bool,
    /// Shows its text alone: every step of its group is a thought.
    pub bare: bool,
    /// The title of the thread it reads.
    pub title: Option<String>,
    /// Stands before the first of several subagents.
    pub agents: Option<AgentGroup>,
    /// What to show of a subagent.
    pub agent: Option<Agent>,
}

pub fn entry_key(item: &str) -> String {
    format!("{ENTRY}{item}")
}

pub fn is_entry_key(key: &str) -> bool {
    key.starts_with(ENTRY)
}

/// What is known of the thread around its steps.
pub struct Scene<'a> {
    pub rows: &'a [VisibleRow],
    pub states: &'a [EntryState],
    pub tools: &'a [Option<Tool>],
    pub activity: &'a Activity,
    pub expanded: &'a HashSet<String>,
    /// By thread id, for the threads that steps read.
    pub titles: &'a HashMap<String, String>,
    pending: HashSet<&'a str>,
    awaits_approval: bool,
    agents: HashMap<&'a str, &'a Row>,
}

impl<'a> Scene<'a> {
    pub fn new(
        projection: &'a ThreadProjection,
        states: &'a [EntryState],
        tools: &'a [Option<Tool>],
        activity: &'a Activity,
        expanded: &'a HashSet<String>,
        titles: &'a HashMap<String, String>,
    ) -> Self {
        let requests = projection.runtime_requests.iter();
        let pending = requests.filter(|request| request.str("status") == Some("pending"));
        let is_approval = |request: &Row| {
            !matches!(
                request.str("kind"),
                Some("user_input" | "auth_refresh" | "dynamic_tool_call")
            )
        };
        Self {
            rows: &projection.visible_turn_items,
            states,
            tools,
            activity,
            expanded,
            titles,
            awaits_approval: pending.clone().any(is_approval),
            pending: pending.map(|request| request.id()).collect(),
            agents: projection
                .subagents
                .iter()
                .map(|agent| (agent.id(), agent))
                .collect(),
        }
    }

    fn run(&self, index: usize) -> Option<&'a str> {
        self.rows[index].item.str("runId")
    }

    fn is_in_active_run(&self, index: usize) -> bool {
        let active = self.activity.run.as_ref().map(|(run, _)| &**run);
        self.activity.working && self.run(index).is_none_or(|run| Some(run) == active)
    }

    /// `workEntryIsVisibleInGroup`: a step of a turn that is over but never finished is noise.
    fn is_noise(&self, index: usize, tool: &Tool) -> bool {
        !tool.failed && (tool.idle || (tool.active && !self.is_in_active_run(index)))
    }

    /// The step at `index`, when it can fold with others.
    fn member(&self, index: usize) -> Option<&'a Tool> {
        let item = &self.rows[index].item;
        let is_set = |key: &str| item.get(key).is_some_and(|value| !value.is_null());
        let is_pending = item.str("type") == Some("approval_request")
            && item
                .str("requestId")
                .is_some_and(|request| self.pending.contains(request));
        self.tools[index]
            .as_ref()
            .filter(|tool| tool.groups && !is_pending && !is_set("deferredWork"))
    }

    fn title(&self, index: usize) -> Option<&'a str> {
        let thread = self.tools[index].as_ref()?.reads.as_ref()?;
        self.titles.get(thread).map(String::as_str)
    }

    pub fn steps(&self, i18n: &I18n) -> Vec<Step> {
        let mut steps = vec![Step::default(); self.rows.len()];
        let last_shown = self.states.iter().rposition(|state| !state.hidden);
        let mut group: Vec<usize> = Vec::new();
        let mut agents: Vec<usize> = Vec::new();
        for index in 0..self.rows.len() {
            let state = &self.states[index];
            let has_header = state.turn_fold.is_some() || state.attempt_fold.is_some();
            let ends = |first: &usize| has_header || self.run(*first) != self.run(index);
            if group.first().is_some_and(ends) {
                self.close(&mut steps, &mut group, false, i18n);
            }
            let started = |first: &usize| has_header || !self.began_together(*first, index);
            if agents.first().is_some_and(started) {
                self.close_agents(&mut steps, &mut agents, i18n);
            }
            if state.hidden {
                continue;
            }
            let id = &*self.rows[index].source_item_id;
            steps[index].open = self.expanded.contains(&entry_key(id));
            steps[index].title = self.title(index).map(str::to_owned);
            if self.rows[index].item.str("type") == Some("subagent") {
                self.close(&mut steps, &mut group, false, i18n);
                agents.push(index);
                continue;
            }
            match self.member(index) {
                Some(tool) if self.is_noise(index, tool) => steps[index].hidden = true,
                Some(_) => {
                    self.close_agents(&mut steps, &mut agents, i18n);
                    group.push(index);
                }
                None => {
                    self.close_agents(&mut steps, &mut agents, i18n);
                    self.close(&mut steps, &mut group, false, i18n);
                }
            }
        }
        self.close_agents(&mut steps, &mut agents, i18n);
        // Only the group that ends the timeline can be what the agent does now.
        let is_live = |last: &usize| {
            self.is_in_active_run(*last)
                && last_shown.is_some_and(|shown| {
                    (*last..=shown).all(|index| {
                        index == *last || steps[index].hidden || self.states[index].hidden
                    })
                })
        };
        let live = group.last().is_some_and(is_live);
        self.close(&mut steps, &mut group, live, i18n);
        steps
    }

    /// Whether nothing but subagents of one provider turn can stand between both.
    fn began_together(&self, first: usize, next: usize) -> bool {
        let next = &self.rows[next].item;
        let is_same = |key: &str| self.rows[first].item.str(key) == next.str(key);
        next.str("type") != Some("subagent") || (is_same("runId") && is_same("providerTurnId"))
    }

    fn close_agents(&self, steps: &mut [Step], agents: &mut Vec<usize>, i18n: &I18n) {
        let members = std::mem::take(agents);
        let Some(first) = members.first().copied() else {
            return;
        };
        let live = |index: usize| {
            let id = self.rows[index].item.str("subagentId")?;
            self.agents.get(id).copied()
        };
        let mut expanded = true;
        if members.len() > 1 {
            let statuses = members.iter();
            let statuses: Vec<&str> = statuses
                .map(|index| subagents::status(&self.rows[*index].item, live(*index)))
                .collect();
            let key = format!("subagent-group:{}", self.rows[first].source_item_id);
            expanded = self.expanded.contains(&key);
            steps[first].agents = Some(subagents::group(key, &statuses, expanded, i18n));
        }
        for index in members {
            steps[index].hidden = !expanded;
            if expanded {
                let item = &self.rows[index].item;
                steps[index].agent = Some(subagents::read(item, live(index), i18n));
            }
        }
    }

    /// Settles how the steps of one group show, and empties it.
    fn close(&self, steps: &mut [Step], group: &mut Vec<usize>, live: bool, i18n: &I18n) {
        let members = std::mem::take(group);
        let tools = |members: &[usize]| -> Vec<&'a Tool> {
            let tools = members.iter();
            tools.filter_map(|at| self.tools[*at].as_ref()).collect()
        };
        let all = tools(&members);
        let Some(latest) = all.last() else {
            return;
        };
        let active = members.iter().rev().copied();
        let active = active.into_iter().find(|at| {
            let tool = self.tools[*at].as_ref();
            tool.is_some_and(|tool| tool.active)
        });
        let is_live = active.is_some() || live;
        if !is_live && all.len() == 1 {
            steps[members[0]].alone = true;
            return;
        }
        // After a failure the agent thinks about what to do next.
        let is_stuck = active.is_none() && live && latest.failed;
        let recent = if live && !is_stuck {
            // A step that is being read does not go into the earlier ones.
            let opened = members.iter().position(|at| steps[*at].open);
            let recent = members.len().saturating_sub(LIVE_STEPS);
            opened.map_or(recent, |opened| recent.min(opened))
        } else {
            0
        };
        let (earlier, recent) = members.split_at(recent);
        // Named by where the group began, so that it stays open while steps come and go.
        let anchor = &self.rows[members[0]].source_item_id;
        let mut fold = |members: &[usize], name: &str, mut group: Group| {
            let Some(first) = members.first() else {
                return;
            };
            group.key = format!("work-group:{anchor}{name}");
            group.expanded = self.expanded.contains(&group.key);
            let thinks = |tool: &&Tool| tool.action == Action::Think;
            let is_bare = group.expanded && tools(members).iter().all(thinks);
            for member in members {
                steps[*member].hidden = !group.expanded;
                steps[*member].bare = is_bare;
            }
            if group.expanded {
                group.thought = None;
            }
            steps[*first].group = Some(group);
        };
        if !earlier.is_empty() {
            let form = "{count, plural, one {{count} earlier step} other {{count} earlier steps}}";
            let tools = tools(earlier);
            let failed = tools.iter().any(|tool| tool.failed);
            let label = i18n.plural(form, earlier.len() as u64);
            fold(
                earlier,
                ":earlier",
                Group::new(label, kind_icon(&tools), failed),
            );
        }
        let mut group = if is_stuck {
            Group::new(i18n.t("Thinking"), Icon::Brain, false)
        } else if is_live {
            let key = format!("work-group:{anchor}");
            let is_open = self.expanded.contains(&key);
            self.live_group(&members, active, live, is_open, i18n)
        } else {
            Group::new(summary(&all, i18n), icon(&all), latest.failed)
        };
        group.tail = live;
        fold(recent, "", group);
    }

    /// The line for what the agent does now. `ends` when the group ends the timeline.
    fn live_group(
        &self,
        members: &[usize],
        active: Option<usize>,
        ends: bool,
        is_open: bool,
        i18n: &I18n,
    ) -> Group {
        let now = active.or(members.last().copied()).unwrap_or_default();
        let item = &self.rows[now].item;
        let Some(tool) = self.tools[now].as_ref() else {
            return Group::new(String::new(), Icon::default(), false);
        };
        let present = active.is_some() || !self.awaits_approval;
        let mut label = labels::live(item, tool, self.title(now), present, i18n);
        let last_thought = members.iter().rev().copied().find(|at| {
            let tool = self.tools[*at].as_ref();
            ends && !is_open && tool.is_some_and(|tool| tool.action == Action::Think)
        });
        let thought = last_thought.map(|at| {
            let text = self.rows[at].item.str("text").unwrap_or_default();
            live_thought::line(text)
        });
        let thought = thought.filter(|line| !line.is_empty());
        if thought.is_some() && last_thought == Some(now) {
            label = i18n.t(if present {
                msg("Thinking")
            } else {
                msg("Thought")
            });
        }
        Group {
            thought,
            ..Group::new(label, tool.icon, tool.failed)
        }
    }
}

impl Group {
    fn new(label: String, icon: Icon, failed: bool) -> Self {
        Self {
            key: String::new(),
            label,
            icon,
            failed,
            expanded: false,
            tail: false,
            thought: None,
        }
    }
}

/// The icon of the app that a group works with, or else [`kind_icon`].
fn icon(tools: &[&Tool]) -> Icon {
    let sourced = tools.iter().find(|tool| tool.source.is_some());
    let surface = sourced.and_then(|tool| tool.surface);
    let surface = surface.or_else(|| tools.iter().rev().find_map(|tool| tool.surface));
    surface.unwrap_or_else(|| kind_icon(tools))
}

/// `toolGroupSummaryKind` and `toolGroupSummaryIconName`
fn kind_icon(tools: &[&Tool]) -> Icon {
    let mut acts = tools.iter().filter(|tool| tool.action != Action::Think);
    let Some(first) = acts.next() else {
        return Icon::Brain;
    };
    let is_pull_request = |tool: &&&Tool| tool.icon == Icon::PullRequest;
    if is_pull_request(&first) && acts.clone().all(|tool| is_pull_request(&tool)) {
        return Icon::PullRequest;
    }
    if acts.clone().any(|tool| tool.action != first.action) {
        return Icon::Hammer;
    }
    match first.action {
        Action::Read => Icon::Eye,
        Action::Edit => Icon::Edit,
        Action::Command => Icon::Terminal,
        Action::CreateThread => Icon::Ortres,
        Action::Browser => Icon::Browser,
        Action::Device => Icon::Device,
        Action::SearchCode => Icon::Search,
        Action::SearchWeb => Icon::Globe,
        // Requests are the only steps without a tool.
        _ if first.icon == Icon::Message && acts.all(|tool| tool.icon == Icon::Message) => {
            Icon::Zap
        }
        _ => Icon::Hammer,
    }
}

/// `toolGroupActionLabel`
fn action_label(action: Action, count: u64, i18n: &I18n) -> String {
    match action {
        Action::Read => i18n.plural("{count, plural, one {Read {count} file} other {Read {count} files}}", count),
        Action::Edit => i18n.plural("{count, plural, one {Changed {count} file} other {Changed {count} files}}", count),
        Action::Command => i18n.plural("{count, plural, one {Ran {count} command} other {Ran {count} commands}}", count),
        Action::CreateThread => i18n.plural("{count, plural, one {Created {count} thread} other {Created {count} threads}}", count),
        Action::Browser => i18n.plural("{count, plural, one {Used browser {count} time} other {Used browser {count} times}}", count),
        Action::Device => i18n.plural("{count, plural, one {Used device controls {count} time} other {Used device controls {count} times}}", count),
        Action::SearchWeb => i18n.plural("{count, plural, one {Searched the web {count} time} other {Searched the web {count} times}}", count),
        Action::SearchCode => i18n.plural("{count, plural, one {Searched code {count} time} other {Searched code {count} times}}", count),
        Action::Think | Action::Other => i18n.plural("{count, plural, one {Used {count} tool} other {Used {count} tools}}", count),
    }
}

/// What steps of a group are counted by.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Own(&'static str),
    Other(Action),
}

/// `summaryActionPriority`
fn priority(kind: Kind) -> u8 {
    match kind {
        Kind::Other(Action::Command | Action::Edit) => 0,
        Kind::Other(Action::Other) => 2,
        Kind::Other(_) => 1,
        Kind::Own(
            "delegate" | "task-cancel" | "thread-create" | "thread-send" | "thread-interrupt"
            | "workflow-stop" | "background-wait" | "schedule-create" | "schedule-update"
            | "schedule-delete" | "schedule-run" | "thread-configure" | "thread-fork"
            | "thread-merge" | "thread-organize" | "thread-update" | "queue-edit" | "queue-cancel"
            | "queue-reorder" | "queue-steer" | "question-respond" | "worktree-handoff"
            | "project-create" | "project-update" | "project-delete" | "project-clone"
            | "environment-update" | "theme-set" | "attachment-prepare" | "attachment-discard"
            | "attachment-send",
        ) => 0,
        Kind::Own(_) => 1,
    }
}

fn join(items: &[String], i18n: &I18n) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => i18n.with(
            "{first} and {second}",
            &[("first", first), ("second", second)],
        ),
        [items @ .., last] => i18n.with(
            "{items}, and {last}",
            &[("items", &items.join(", ")), ("last", last)],
        ),
    }
}

/// Edits count by file: one file changed twice is one change.
fn count(action: Action, tools: &[&Tool]) -> usize {
    if action != Action::Edit {
        return tools.len();
    }
    let files: HashSet<_> = tools.iter().flat_map(|tool| &tool.files).collect();
    let nameless = tools.iter().filter(|tool| tool.files.is_empty());
    files.len() + nameless.count()
}

/// `summarizeToolGroup`: the two actions that matter most, in the order they began.
fn summary(tools: &[&Tool], i18n: &I18n) -> String {
    let acts: Vec<&Tool> = tools
        .iter()
        .copied()
        .filter(|tool| tool.action != Action::Think)
        .collect();
    if acts.is_empty() {
        let count = tools.len().to_string();
        return i18n.with("Thought (×{count})", &[("count", &count)]);
    }
    let mut sources: Vec<(&str, &str, bool)> = Vec::new();
    let mut groups: Vec<(Kind, Vec<&Tool>)> = Vec::new();
    for tool in &acts {
        let kind = match &tool.call {
            Some(call) => Kind::Own(call.action),
            None => Kind::Other(tool.action),
        };
        if let Some(source) = &tool.source {
            if !sources.iter().any(|(key, ..)| *key == source.key) {
                sources.push((&source.key, &source.name, source.is_integration));
            }
        } else if let Some((_, held)) = groups.iter_mut().find(|(held, _)| *held == kind) {
            held.push(tool);
        } else {
            groups.push((kind, vec![tool]));
        }
    }
    let mut chosen: Vec<usize> = (0..groups.len()).collect();
    chosen.sort_by_key(|at| (priority(groups[*at].0), *at));
    let left: usize = chosen.iter().skip(2).map(|at| groups[*at].1.len()).sum();
    chosen.truncate(2);
    chosen.sort_unstable();
    let mut labels = Vec::new();
    if !sources.is_empty() {
        let mut names: Vec<String> = Vec::new();
        for (_, name, _) in &sources {
            if !names.iter().any(|held| held == name) {
                names.push((*name).to_owned());
            }
        }
        let shown = join(&names, i18n);
        labels.push(if !sources.iter().all(|(.., is_integration)| *is_integration) {
            i18n.with("Used {names}", &[("names", &shown)])
        } else {
            let form = msg("{count, plural, =1 {Used {names} integration} other {Used {names} integrations}}");
            fill(&exact_plural(form, names.len() as u64, i18n), "names", &shown)
        });
    }
    labels.extend(chosen.iter().map(|at| {
        let (kind, tools) = &groups[*at];
        // A thread that was made outside a call names the group when it comes first.
        let is_call = tools
            .first()
            .is_some_and(|tool| tool.action != Action::CreateThread);
        match kind {
            Kind::Own(_) if is_call => {
                let calls: Vec<&Call> = tools
                    .iter()
                    .filter_map(|tool| tool.call.as_deref())
                    .collect();
                summary::summarize(&calls, i18n)
            }
            Kind::Own(_) => action_label(Action::CreateThread, tools.len() as u64, i18n),
            Kind::Other(action) => action_label(*action, count(*action, tools) as u64, i18n),
        }
    }));
    if left > 0 {
        labels.push(i18n.plural("{count, plural, one {Performed {count} other action} other {Performed {count} other actions}}", left as u64));
    }
    for label in labels.iter_mut().skip(1) {
        let mut chars = label.chars();
        if let Some(first) = chars.next() {
            *label = first.to_lowercase().chain(chars).collect();
        }
    }
    join(&labels, i18n)
}

/// A plural whose form for one is written `=1`, which [`I18n::plural`] does not know.
pub fn exact_plural(message: &str, count: u64, i18n: &I18n) -> String {
    if count != 1 {
        return i18n.plural(message, count);
    }
    let message = i18n.t(message);
    I18n.plural(&message.replacen("=1 {", "one {", 1), 1)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "groups_tests.rs"]
mod tests;
