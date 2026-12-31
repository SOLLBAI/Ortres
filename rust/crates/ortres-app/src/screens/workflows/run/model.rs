//! What the web app knows of workflow runs without drawing them: the records of
//! `packages/contracts/src/workflow.ts` and the rules of
//! `packages/client-runtime/src/workflows.ts`.

use std::collections::{BTreeMap, HashMap, HashSet};

use ortres_shared::date_parse::date_parse;
use ortres_shared::orchestration_timing::format_duration;
use serde::Deserialize;
use serde_json::Value;

use super::strings as copy;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Run {
    pub run_id: String,
    pub workflow: String,
    pub title: String,
    pub status: String,
    pub detail: Option<String>,
    pub result: Value,
    pub pauses: u64,
    pub retired: bool,
    pub resumes_at: Option<String>,
    pub parent_run_id: Option<String>,
    pub parent_step: Option<String>,
    pub started_at: String,
    pub updated_at: String,
    pub ended_at: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Step {
    pub name: String,
    pub kind: String,
    pub status: String,
    pub attempts: u64,
    pub detail: Option<String>,
    pub thread_id: Option<String>,
    pub environment_id: Option<String>,
    pub result: Value,
    pub said: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadTarget {
    pub thread_id: String,
    /// The linked environment the thread is in; `None` when it is the run's own.
    pub environment_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Question {
    pub run_id: String,
    pub name: String,
    pub request: Value,
    pub kind: Option<String>,
    pub asked_at: String,
    pub thread: Option<ThreadTarget>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Ask {
    pub kind: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Summary {
    pub name: String,
    pub triggers: Vec<String>,
    pub asks: Vec<Ask>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DefinitionState {
    pub revision: u64,
    pub problem: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Snapshot {
    pub workflows: Vec<Summary>,
    pub runs: Vec<Run>,
    pub questions: Vec<Question>,
    pub definition: Option<DefinitionState>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Reference {
    pub kind: String,
    pub key: String,
    pub address: Value,
    pub title: String,
    pub url: Option<String>,
    pub state: Option<String>,
    pub steps: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Detail {
    pub steps: Vec<Step>,
    pub references: Vec<Reference>,
}

/// What the list and the feed read of an agent's thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentShell {
    pub title: String,
    pub step: Option<String>,
    pub model: String,
    pub starting: bool,
    pub asks: bool,
    pub waits_approval: bool,
}

impl AgentShell {
    /// From an `OrchestrationV2ThreadShell` record.
    pub fn read(row: &Value) -> Self {
        fn text(value: Option<&Value>) -> &str {
            value.and_then(Value::as_str).unwrap_or_default()
        }
        let flag = |key: &str| row.get(key).and_then(Value::as_bool) == Some(true);
        let status = text(row.get("runtime").and_then(|it| it.get("status")));
        Self {
            title: text(row.get("title")).to_owned(),
            step: row
                .get("workflowRun")
                .and_then(|it| it.get("step"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            model: format_model_slug_name(text(
                row.get("modelSelection").and_then(|it| it.get("model")),
            )),
            starting: matches!(status, "preparing" | "starting"),
            asks: flag("hasPendingUserInput"),
            waits_approval: flag("hasPendingApprovals"),
        }
    }
}

/// `formatModelSlugName` of `packages/shared/src/model.ts`.
pub fn format_model_slug_name(slug: &str) -> String {
    let at = slug.rfind('/').map_or(0, |at| at + 1);
    let (prefix, name) = slug.split_at(at);
    let lower = name.to_ascii_lowercase();
    let versioned = |family: &str| {
        lower
            .strip_prefix(family)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    if versioned("gpt") {
        let mut out = String::from("GPT");
        let mut after_dash = false;
        for c in name[3..].chars() {
            out.push(if after_dash {
                c.to_ascii_uppercase()
            } else {
                c
            });
            after_dash = c == '-';
        }
        return format!("{prefix}{out}");
    }
    let claude = ["opus", "sonnet", "haiku", "fable"]
        .iter()
        .any(|family| versioned(&format!("claude-{family}")));
    if !claude
        && !["gemini", "grok", "composer"]
            .iter()
            .any(|it| versioned(it))
    {
        return slug.to_owned();
    }
    let mut parts: Vec<String> = name.split('-').map(str::to_owned).collect();
    // `claude-opus-4-6` reads as `Claude Opus 4.6`.
    let is_minor = |part: &str| {
        let digits = part.split('[').next().unwrap_or_default();
        (1..=2).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    };
    if claude && parts.len() > 3 && is_minor(&parts[3]) {
        let minor = parts.remove(3);
        parts[2] = format!("{}.{minor}", parts[2]);
    }
    let words: Vec<String> = parts
        .iter()
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        })
        .collect();
    format!("{prefix}{}", words.join(" "))
}

pub fn time_ms(text: &str) -> i64 {
    date_parse(text).unwrap_or(0)
}

pub fn duration(ms: i64) -> String {
    format_duration(ms as f64)
}

/// A time still counting is told to the second.
pub fn whole_seconds(ms: i64) -> i64 {
    ((ms + 500).div_euclid(1000) * 1000).max(1000)
}

/// `formatRelativeTimeLabel`.
pub fn relative_label(value: &str, now_ms: i64) -> String {
    let Some(then) = date_parse(value) else {
        return String::new();
    };
    let seconds = (now_ms - then).max(0) / 1000;
    let (template, count) = match seconds {
        0..60 => return copy::JUST_NOW.to_owned(),
        60..3_600 => (copy::MINUTES_AGO, seconds / 60),
        3_600..86_400 => (copy::HOURS_AGO, seconds / 3_600),
        _ => (copy::DAYS_AGO, seconds / 86_400),
    };
    template.replace("{count}", &count.to_string())
}

pub fn nth_try(count: u64) -> String {
    match count {
        1..=3 => copy::NTH_TRY[count as usize - 1].to_owned(),
        _ => copy::COUNT_TRY.replace("{count}", &count.to_string()),
    }
}

pub struct QuestionView {
    pub title: String,
    pub choices: Vec<String>,
    pub body: Option<String>,
}

/// `request` is whatever the workflow handed `ask`, so a part of another shape is left out.
pub fn read_question(question: &Question) -> QuestionView {
    let filled = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned)
    };
    let request = &question.request;
    QuestionView {
        title: filled(request.get("title")).unwrap_or_else(|| question.name.clone()),
        choices: request
            .get("choices")
            .and_then(Value::as_array)
            .map(|choices| {
                choices
                    .iter()
                    .filter_map(|choice| choice.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        body: filled(request.get("data").and_then(|data| data.get("body"))),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub run: Run,
    pub children: Vec<Node>,
    pub questions: Vec<Question>,
}

#[derive(Clone, Debug, Default)]
pub struct Section {
    pub name: String,
    /// `None` when the workflow is not registered any more.
    pub triggers: Option<Vec<String>>,
    pub active: Vec<Node>,
    pub finished: Vec<Node>,
    pub invoked_only: bool,
    pub never_ran: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Groups {
    pub needs_you: Vec<Node>,
    pub workflows: Vec<Section>,
}

fn needs_person(node: &Node) -> bool {
    !node.questions.is_empty()
        || node.run.status == "paused"
        || node.children.iter().any(needs_person)
}

fn is_hidden(run: &Run) -> bool {
    run.status == "skipped" && run.parent_run_id.is_none()
}

/// The runs a list shows, and how many skipped ones there are.
pub fn listed_runs(runs: &[Run], show_skipped: bool) -> (Vec<&Run>, usize) {
    let skipped = runs.iter().filter(|run| is_hidden(run)).count();
    let listed = runs
        .iter()
        .filter(|run| show_skipped || !is_hidden(run))
        .collect();
    (listed, skipped)
}

pub fn group_runs(workflows: &[Summary], runs: &[&Run], questions: &[Question]) -> Groups {
    let listed: HashSet<&str> = runs.iter().map(|run| run.run_id.as_str()).collect();
    let mut children: HashMap<&str, Vec<&Run>> = HashMap::new();
    let mut roots: Vec<&Run> = Vec::new();
    for &run in runs {
        match run.parent_run_id.as_deref() {
            Some(parent) if listed.contains(parent) => {
                children.entry(parent).or_default().push(run)
            }
            _ => roots.push(run),
        }
    }
    fn node(run: &Run, children: &HashMap<&str, Vec<&Run>>, questions: &[Question]) -> Node {
        let mut below: Vec<&Run> = children
            .get(run.run_id.as_str())
            .cloned()
            .unwrap_or_default();
        below.sort_by(|left, right| left.started_at.cmp(&right.started_at));
        Node {
            run: run.clone(),
            questions: questions
                .iter()
                .filter(|question| question.run_id == run.run_id)
                .cloned()
                .collect(),
            children: below
                .into_iter()
                .map(|child| node(child, children, questions))
                .collect(),
        }
    }
    let mut needs_you = Vec::new();
    let mut sections: BTreeMap<String, (Vec<Node>, Vec<Node>)> = BTreeMap::new();
    for root in &roots {
        let root = node(root, &children, questions);
        if needs_person(&root) {
            needs_you.push(root);
            continue;
        }
        let section = sections.entry(root.run.workflow.clone()).or_default();
        if root.run.ended_at.is_none() {
            section.0.push(root);
        } else {
            section.1.push(root);
        }
    }
    let registered: HashMap<&str, &Summary> = workflows
        .iter()
        .map(|workflow| (workflow.name.as_str(), workflow))
        .collect();
    let has_runs: HashSet<&str> = runs.iter().map(|run| run.workflow.as_str()).collect();
    let has_roots: HashSet<&str> = roots.iter().map(|run| run.workflow.as_str()).collect();
    let mut names: Vec<String> = sections.keys().cloned().collect();
    names.extend(registered.keys().map(|name| (*name).to_owned()));
    names.extend(has_runs.iter().map(|name| (*name).to_owned()));
    names.sort();
    names.dedup();
    let mut workflows: Vec<Section> = names
        .into_iter()
        .map(|name| {
            let (active, finished) = sections.remove(&name).unwrap_or_default();
            Section {
                triggers: registered
                    .get(name.as_str())
                    .map(|workflow| workflow.triggers.clone()),
                invoked_only: has_runs.contains(name.as_str())
                    && !has_roots.contains(name.as_str()),
                never_ran: !has_runs.contains(name.as_str()),
                active,
                finished,
                name,
            }
        })
        .collect();
    let rank = |section: &Section| match (section.active.is_empty(), section.finished.is_empty()) {
        (false, _) => 0,
        (true, false) => 1,
        (true, true) => 2,
    };
    workflows.sort_by_key(rank);
    Groups {
        needs_you,
        workflows,
    }
}

fn flatten<'a>(nodes: impl IntoIterator<Item = &'a Node>, into: &mut Vec<&'a Node>) {
    for node in nodes {
        into.push(node);
        flatten(&node.children, into);
    }
}

pub fn all_nodes(groups: &Groups) -> Vec<&Node> {
    let mut all = Vec::new();
    flatten(&groups.needs_you, &mut all);
    for section in &groups.workflows {
        flatten(section.active.iter().chain(&section.finished), &mut all);
    }
    all
}

pub fn default_run_id(groups: &Groups) -> Option<&str> {
    let mut waiting = Vec::new();
    flatten(&groups.needs_you, &mut waiting);
    let waiting = waiting
        .into_iter()
        .find(|node| !node.questions.is_empty() || node.run.status == "paused");
    waiting
        .or_else(|| {
            groups
                .workflows
                .iter()
                .find_map(|section| section.active.first())
        })
        .or_else(|| {
            let finished = groups.workflows.iter().flat_map(|it| &it.finished);
            // The first of the latest, as a stable sort would put it.
            finished.reduce(|best, node| {
                if node.run.updated_at > best.run.updated_at {
                    node
                } else {
                    best
                }
            })
        })
        .map(|node| node.run.run_id.as_str())
}

pub fn trigger_line(section: &Section) -> String {
    let Some(triggers) = &section.triggers else {
        return copy::NOT_REGISTERED.to_owned();
    };
    if section.invoked_only {
        copy::PART_OF_OTHERS.to_owned()
    } else if triggers.is_empty() {
        copy::STARTED_BY_HAND.to_owned()
    } else {
        copy::STARTS_ON.replace("{triggers}", &triggers.join(", "))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListTab {
    NeedsYou,
    Running,
    All,
}

pub fn list_of(groups: &Groups, tab: ListTab) -> Vec<&Node> {
    fn by_change<'a>(mut nodes: Vec<&'a Node>) -> Vec<&'a Node> {
        nodes.sort_by(|left, right| right.run.updated_at.cmp(&left.run.updated_at));
        nodes
    }
    let needs_you = || by_change(groups.needs_you.iter().collect());
    let running = || by_change(groups.workflows.iter().flat_map(|it| &it.active).collect());
    match tab {
        ListTab::NeedsYou => needs_you(),
        ListTab::Running => running(),
        ListTab::All => {
            let finished = groups
                .workflows
                .iter()
                .flat_map(|it| &it.finished)
                .collect();
            [needs_you(), running(), by_change(finished)].concat()
        }
    }
}

pub fn default_tab(groups: &Groups) -> ListTab {
    if !groups.needs_you.is_empty() {
        ListTab::NeedsYou
    } else if groups.workflows.iter().any(|it| !it.active.is_empty()) {
        ListTab::Running
    } else {
        ListTab::All
    }
}

pub fn involves(node: &Node, workflow: &str) -> bool {
    node.run.workflow == workflow || node.children.iter().any(|it| involves(it, workflow))
}

/// The kind of the questions whose workflow declares no kind for them.
pub const OTHER_KIND: &str = "";

fn listed_kind<'a>(workflows: &[Summary], node: &Node, question: &'a Question) -> &'a str {
    let declared = workflows
        .iter()
        .find(|workflow| workflow.name == node.run.workflow);
    match &question.kind {
        Some(kind) if declared.is_some_and(|it| it.asks.iter().any(|ask| &ask.kind == kind)) => {
            kind
        }
        _ => OTHER_KIND,
    }
}

/// The first of these runs that itself asks a question listed under `kind`.
pub fn asking_kind<'a>(workflows: &[Summary], nodes: &[&'a Node], kind: &str) -> Option<&'a Node> {
    let mut all = Vec::new();
    flatten(nodes.iter().copied(), &mut all);
    all.into_iter().find(|node| {
        node.questions
            .iter()
            .any(|question| listed_kind(workflows, node, question) == kind)
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionKind {
    pub kind: String,
    /// `None` for the questions of no kind.
    pub label: Option<String>,
    pub count: usize,
}

pub fn question_kinds(
    workflows: &[Summary],
    nodes: &[&Node],
    picked: Option<&str>,
) -> Vec<QuestionKind> {
    let mut all = Vec::new();
    flatten(nodes.iter().copied(), &mut all);
    let mut counts: Vec<(String, usize)> = Vec::new();
    for node in all {
        for question in &node.questions {
            let kind = listed_kind(workflows, node, question);
            match counts.iter_mut().find(|(known, _)| known == kind) {
                Some((_, count)) => *count += 1,
                None => counts.push((kind.to_owned(), 1)),
            }
        }
    }
    let mut labels: Vec<(&str, &str)> = Vec::new();
    for ask in workflows.iter().flat_map(|workflow| &workflow.asks) {
        if !labels.iter().any(|(kind, _)| *kind == ask.kind) {
            labels.push((&ask.kind, &ask.label));
        }
    }
    if let Some(picked) = picked
        && !counts.iter().any(|(kind, _)| kind == picked)
    {
        counts.push((picked.to_owned(), 0));
    }
    let other = counts
        .iter()
        .position(|(kind, _)| kind == OTHER_KIND)
        .map(|at| counts.remove(at).1);
    if counts.is_empty() && picked.is_none() {
        return Vec::new();
    }
    let mut order: Vec<String> = labels.iter().map(|(kind, _)| (*kind).to_owned()).collect();
    for (kind, _) in &counts {
        if !order.contains(kind) {
            order.push(kind.clone());
        }
    }
    let mut kinds: Vec<QuestionKind> = order
        .into_iter()
        .filter_map(|kind| {
            let count = counts.iter().find(|(known, _)| *known == kind)?.1;
            let label = labels.iter().find(|(known, _)| *known == kind);
            let label = label.map_or_else(|| kind.clone(), |(_, label)| (*label).to_owned());
            Some(QuestionKind {
                label: Some(label),
                kind,
                count,
            })
        })
        .collect();
    if let Some(count) = other {
        kinds.push(QuestionKind {
            kind: OTHER_KIND.to_owned(),
            label: None,
            count,
        });
    }
    kinds
}

/// The letters and the tone, of 5, that stand for a workflow wherever it shows.
pub fn chip(name: &str) -> (String, usize) {
    let parts: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect();
    let letters: String = match parts.as_slice() {
        [first, second, ..] => first
            .chars()
            .take(1)
            .chain(second.chars().take(1))
            .collect(),
        _ => parts
            .first()
            .copied()
            .unwrap_or(name)
            .chars()
            .take(2)
            .collect(),
    };
    let hash = name
        .chars()
        .fold(0_u32, |hash, c| (hash * 31 + u32::from(c)) % 9973);
    (letters.to_uppercase(), (hash % 5) as usize)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunTone {
    Input,
    Failed,
    Working,
    Quiet,
    Done,
}

pub fn run_state(node: &Node) -> (&'static str, RunTone) {
    let input = (copy::NEEDS_YOU, RunTone::Input);
    let working = (copy::WORKING_STATE, RunTone::Working);
    if !node.questions.is_empty() {
        return input;
    }
    match node.run.status.as_str() {
        "paused" => (copy::PAUSED, RunTone::Failed),
        "running" => working,
        "waiting" => {
            let detail = node.run.detail.as_deref().unwrap_or_default();
            if detail.starts_with("agent ") {
                working
            } else if detail.starts_with("sleep ") {
                (copy::SLEEPING, RunTone::Quiet)
            } else if node.children.iter().any(needs_person) {
                input
            } else {
                (copy::WAITING_STATE, RunTone::Quiet)
            }
        }
        "completed" => (copy::DONE, RunTone::Done),
        "stopped" => (copy::STOPPED, RunTone::Quiet),
        "skipped" => (copy::SKIPPED, RunTone::Quiet),
        _ => (copy::CANCELLED, RunTone::Quiet),
    }
}

fn first_line(text: &str) -> String {
    text.trim()
        .split('\n')
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// What the run is at, in one line.
pub fn run_now(node: &Node) -> String {
    let run = &node.run;
    let detail = run.detail.as_deref().unwrap_or_default().trim();
    if let Some(asked) = node.questions.first() {
        let question = read_question(asked).title;
        let more = node.questions.len() - 1;
        return if more > 0 {
            copy::ASKS_MORE
                .replace("{more}", &more.to_string())
                .replace("{question}", &question)
        } else {
            copy::ASKS.replace("{question}", &question)
        };
    }
    let mut below = Vec::new();
    flatten(&node.children, &mut below);
    let holding = below
        .iter()
        .find(|child| !child.questions.is_empty() || child.run.status == "paused");
    match run.status.as_str() {
        "paused" if detail.is_empty() => copy::STEP_FAILED.to_owned(),
        "paused" => first_line(detail),
        "running" => copy::RUNNING_OWN_STEPS.to_owned(),
        "waiting" => {
            if let Some(holding) = holding {
                return format!("{}: {}", holding.run.title, run_now(holding));
            }
            if let Some(step) = detail.strip_prefix("agent ") {
                return copy::STEP_IS_WORKING.replace("{step}", step);
            }
            if let Some(step) = detail.strip_prefix("sleep ") {
                return copy::SLEEPING_AT.replace("{step}", step);
            }
            let open: Vec<&&Node> = below
                .iter()
                .filter(|child| child.run.ended_at.is_none())
                .collect();
            match open.as_slice() {
                [] if detail.is_empty() => copy::WAITING_STATE.to_owned(),
                [] => copy::WAITING_FOR.replace("{step}", detail),
                [one] => copy::RUNS_RUN.replace("{run}", &one.run.title),
                many => copy::RUNS_UNDER_WAY.replace("{count}", &many.len().to_string()),
            }
        }
        "completed" => match result_lines(&run.result).first() {
            None => copy::FINISHED.to_owned(),
            Some((None, value)) => first_line(value),
            Some((Some(label), value)) => first_line(&format!("{label}: {value}")),
        },
        _ if detail.is_empty() => copy::ENDED_EARLY.to_owned(),
        _ => first_line(detail),
    }
}

fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A result as lines of names and values.
pub fn result_lines(result: &Value) -> Vec<(Option<String>, String)> {
    match result {
        Value::Null => Vec::new(),
        Value::Object(fields) => fields
            .iter()
            .map(|(label, value)| (Some(label.clone()), plain(value)))
            .collect(),
        other => vec![(None, plain(other))],
    }
}

/// A step that took less than this and involved nobody is grouped with its neighbours.
const QUICK_STEP_MS: i64 = 1_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Beat {
    /// `step`, `wait`, `agent`, `ask`, `sleep`, or `run` for an invoked run.
    pub kind: String,
    pub name: String,
    pub status: String,
    pub attempts: u64,
    pub detail: Option<String>,
    pub result: Value,
    pub said: Option<String>,
    pub start_ms: i64,
    pub end_ms: i64,
    pub thread: Option<ThreadTarget>,
    pub child: Option<Run>,
    pub parallel: bool,
}

impl Beat {
    pub fn is_running(&self) -> bool {
        self.status == "running"
    }

    pub fn elapsed(&self) -> i64 {
        let elapsed = self.end_ms - self.start_ms;
        if self.is_running() {
            whole_seconds(elapsed)
        } else {
            elapsed
        }
    }

    fn open_end(&self) -> i64 {
        if self.is_running() {
            i64::MAX
        } else {
            self.end_ms
        }
    }

    fn is_pause(&self) -> bool {
        matches!(self.kind.as_str(), "sleep" | "wait")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum FeedRow {
    Quick {
        steps: Vec<Step>,
        start_ms: i64,
        end_ms: i64,
    },
    Beat(Beat),
    Together(Vec<Beat>),
}

fn beats_of(rows: &[FeedRow]) -> Vec<&Beat> {
    rows.iter()
        .flat_map(|row| match row {
            FeedRow::Quick { .. } => Vec::new(),
            FeedRow::Beat(beat) => vec![beat],
            FeedRow::Together(beats) => beats.iter().collect(),
        })
        .collect()
}

/// `buildWorkflowTimeline` and `buildWorkflowFeed`.
pub fn build_feed(run: &Run, steps: &[Step], children: &[Node], now_ms: i64) -> Vec<FeedRow> {
    let by_step: HashMap<&str, &Run> = children
        .iter()
        .filter(|child| child.run.parent_run_id.as_deref() == Some(run.run_id.as_str()))
        .filter_map(|child| Some((child.run.parent_step.as_deref()?, &child.run)))
        .collect();
    let start = time_ms(&run.started_at);
    let now = steps
        .iter()
        .map(|step| time_ms(step.ended_at.as_deref().unwrap_or(&step.started_at)))
        .fold(now_ms.max(start), i64::max);
    let mut rows: Vec<FeedRow> = Vec::new();
    let mut quick: Vec<Step> = Vec::new();
    let flush = |quick: &mut Vec<Step>, rows: &mut Vec<FeedRow>| {
        let (Some(first), Some(last)) = (quick.first(), quick.last()) else {
            return;
        };
        rows.push(FeedRow::Quick {
            start_ms: time_ms(&first.started_at),
            end_ms: time_ms(last.ended_at.as_deref().unwrap_or(&last.started_at)),
            steps: std::mem::take(quick),
        });
    };
    for step in steps {
        if step.kind == "step"
            && let Some(name) = step.name.strip_suffix("/start")
            && by_step.contains_key(name)
        {
            continue;
        }
        let step_start = time_ms(&step.started_at);
        let step_end = step.ended_at.as_deref().map_or(now, time_ms);
        let child = (step.kind == "wait")
            .then(|| by_step.get(step.name.as_str()))
            .flatten();
        let is_beat = step.kind != "step"
            || step.status != "completed"
            || step.attempts > 1
            || step_end - step_start >= QUICK_STEP_MS;
        if !is_beat {
            quick.push(step.clone());
            continue;
        }
        flush(&mut quick, &mut rows);
        rows.push(FeedRow::Beat(Beat {
            kind: if child.is_some() {
                "run".to_owned()
            } else {
                step.kind.clone()
            },
            name: step.name.clone(),
            status: step.status.clone(),
            attempts: step.attempts,
            detail: step.detail.clone(),
            result: step.result.clone(),
            said: step.said.clone(),
            start_ms: step_start,
            end_ms: step_end.max(step_start),
            thread: step.thread_id.clone().map(|thread_id| ThreadTarget {
                thread_id,
                environment_id: step.environment_id.clone(),
            }),
            child: child.map(|run| (*run).clone()),
            parallel: false,
        }));
    }
    flush(&mut quick, &mut rows);

    let spans: Vec<(i64, i64)> = beats_of(&rows)
        .iter()
        .map(|beat| (beat.start_ms, beat.open_end()))
        .collect();
    let mut grouped = Vec::new();
    let mut together: Vec<Beat> = Vec::new();
    let mut until = 0;
    let mut index = 0;
    let close = |together: &mut Vec<Beat>, grouped: &mut Vec<FeedRow>| match together.len() {
        0 => {}
        1 => grouped.extend(together.pop().map(FeedRow::Beat)),
        _ => grouped.push(FeedRow::Together(std::mem::take(together))),
    };
    for row in rows {
        let FeedRow::Beat(mut beat) = row else {
            close(&mut together, &mut grouped);
            grouped.push(row);
            continue;
        };
        let (from, to) = spans[index];
        beat.parallel = spans
            .iter()
            .enumerate()
            .any(|(other, (start, end))| other != index && from < *end && *start < to);
        index += 1;
        if !together.is_empty() && beat.parallel && beat.start_ms < until {
            until = until.max(to);
        } else {
            close(&mut together, &mut grouped);
            until = to;
        }
        together.push(beat);
    }
    close(&mut together, &mut grouped);
    grouped
}

/// The failed step a paused run stopped at, unless it went on past it.
pub fn paused_beat<'a>(rows: &'a [FeedRow], status: &str) -> Option<&'a Beat> {
    if status != "paused" {
        return None;
    }
    let failed = beats_of(rows)
        .into_iter()
        .rfind(|beat| beat.status == "failed")?;
    let went_on = rows.iter().any(|row| match row {
        FeedRow::Together(beats) => beats
            .iter()
            .any(|beat| beat != failed && beat.start_ms >= failed.end_ms),
        FeedRow::Beat(beat) => beat != failed && beat.start_ms >= failed.end_ms,
        FeedRow::Quick { start_ms, .. } => *start_ms >= failed.end_ms,
    });
    (!went_on).then_some(failed)
}

fn flow_focus(rows: &[FeedRow], node: &Node) -> Option<String> {
    let beats = beats_of(rows);
    let step = |beat: &Beat| format!("step:{}", beat.name);
    if let Some(asked) = node.questions.first() {
        let at = beats.iter().find(|beat| {
            beat.kind == "ask"
                && beat.is_running()
                && node.questions.iter().any(|it| it.name == beat.name)
        });
        return Some(at.map_or_else(|| format!("question:{}", asked.name), |beat| step(beat)));
    }
    if node.run.status == "paused" {
        return Some(paused_beat(rows, "paused").map_or_else(|| "pause".to_owned(), step));
    }
    if node.run.ended_at.is_some() {
        return Some("end".to_owned());
    }
    beats
        .iter()
        .rfind(|beat| beat.is_running())
        .or(beats.last())
        .map(|beat| step(beat))
}

pub fn answer(result: &Value) -> Option<(String, Option<String>)> {
    let choice = result.get("choice")?.as_str()?;
    let reason = result
        .get("reason")
        .and_then(Value::as_str)
        .filter(|reason| !reason.trim().is_empty());
    Some((choice.to_owned(), reason.map(str::to_owned)))
}

const FACT_LENGTH: usize = 48;
const FACTS_SHOWN: usize = 6;
const PROSE_LENGTH: usize = 80;

/// The length as the web counts it.
fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

fn words(key: &str) -> String {
    let mut out = String::new();
    let mut after_lower = false;
    for c in key.chars() {
        if c == '_' || c == '-' {
            if !out.ends_with(' ') {
                out.push(' ');
            }
            after_lower = false;
            continue;
        }
        if after_lower && c.is_ascii_uppercase() {
            out.push(' ');
        }
        after_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        out.extend(c.to_lowercase());
    }
    out
}

fn fact(value: &Value) -> Option<String> {
    match value {
        Value::Bool(yes) => Some(if *yes { "yes" } else { "no" }.to_owned()),
        Value::Number(number) => Some(number.to_string()),
        Value::String(text) => {
            let text = text.trim();
            (!text.is_empty() && length(text) <= FACT_LENGTH && !text.contains('\n'))
                .then(|| text.to_owned())
        }
        Value::Array(items) if (1..=4).contains(&items.len()) => {
            let parts: Option<Vec<String>> = items.iter().map(fact).collect();
            let joined = parts?.join(", ");
            (length(&joined) <= FACT_LENGTH).then_some(joined)
        }
        _ => None,
    }
}

/// What an agent said, and the short values of its result.
pub fn agent_summary(beat: &Beat) -> (Option<String>, Vec<(String, String)>) {
    let kept = beat.said.as_deref().unwrap_or_default().trim();
    let kept = (!kept.is_empty()).then(|| kept.to_owned());
    match &beat.result {
        Value::String(text) => {
            let text = text.trim();
            let said = kept.or_else(|| (!text.is_empty()).then(|| text.to_owned()));
            (said, Vec::new())
        }
        Value::Object(fields) => {
            let prose = fields
                .values()
                .filter_map(Value::as_str)
                .filter(|text| length(text.trim()) >= PROSE_LENGTH)
                // The first of the longest, as a stable sort would put it.
                .reduce(|best, text| {
                    if length(text) > length(best) {
                        text
                    } else {
                        best
                    }
                });
            let said = kept.or_else(|| prose.map(|text| text.trim().to_owned()));
            let facts = fields
                .iter()
                .filter_map(|(key, value)| Some((words(key), fact(value)?)))
                .take(FACTS_SHOWN)
                .collect();
            (said, facts)
        }
        _ => (kept, Vec::new()),
    }
}

/// The first paragraphs of a long reply; `None` when it is short enough to show whole.
pub fn said_start(said: &str, limit: usize) -> Option<String> {
    if said.chars().count() <= limit {
        return None;
    }
    let mut paragraphs = said.split("\n\n").map(|it| it.trim_start_matches('\n'));
    let mut kept = paragraphs.next().unwrap_or_default().to_owned();
    for paragraph in paragraphs {
        if kept.chars().count() + paragraph.chars().count() + 2 > limit {
            break;
        }
        kept = format!("{kept}\n\n{paragraph}");
    }
    if kept.chars().count() > limit * 2 {
        let cut: String = kept.chars().take(limit + 1).collect();
        let end = cut.rfind(' ').filter(|at| *at > 0);
        let end = end.unwrap_or_else(|| cut.char_indices().nth(limit).map_or(cut.len(), |it| it.0));
        kept = format!("{}…", &cut[..end]);
    }
    (kept != said).then_some(kept)
}

/// How long a step took, short enough for its row.
pub fn step_time(ms: i64) -> String {
    if ms < 10_000 && ms % 1000 != 0 {
        return format!("{:.1}s", ms.max(100) as f64 / 1000.0);
    }
    let seconds = (ms + 500) / 1000;
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        duration(ms)
    }
}

/// The first sentence of the first line that says something, without its markdown.
pub fn one_line(text: &str) -> String {
    let line = text
        .split('\n')
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with('#')
                && !line.starts_with("```")
                && !line.starts_with('|')
        })
        .unwrap_or_default();
    let marker = line.split_once(char::is_whitespace).filter(|(mark, _)| {
        matches!(*mark, "-" | "*" | ">")
            || mark
                .strip_suffix('.')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    });
    let mut rest = marker.map_or(line, |(_, rest)| rest.trim_start());
    let mut plain = String::new();
    // Links read as their text.
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let link = after.find("](").and_then(|close| {
            let end = after[close + 2..].find(')')?;
            Some((&after[..close], close + 2 + end + 1))
        });
        match link {
            Some((label, length)) => {
                plain.push_str(&rest[..open]);
                plain.push_str(label);
                rest = &after[length..];
            }
            None => {
                plain.push_str(&rest[..open + 1]);
                rest = after;
            }
        }
    }
    plain.push_str(rest);
    let plain = plain.replace('`', "").replace("**", "").replace("__", "");
    let end = plain.char_indices().find(|(at, c)| {
        matches!(c, '.' | '!' | '?')
            && plain[at + 1..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
    });
    match end {
        Some((at, _)) => plain[..=at].to_owned(),
        None => plain,
    }
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// The short name of something a run touched.
pub fn reference_label(reference: &Reference) -> String {
    let address = &reference.address;
    if reference.kind == "pullRequest"
        && let Some(number) = address.get("number").and_then(Value::as_u64)
    {
        return format!("#{number}");
    }
    if reference.kind == "issue"
        && let Some(key) = address.get("key").and_then(Value::as_str)
    {
        return if is_number(key) {
            format!("#{key}")
        } else {
            key.to_owned()
        };
    }
    if reference.title.is_empty() {
        reference.kind.clone()
    } else {
        reference.title.clone()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Working,
    Input,
    Quiet,
    Done,
    Failed,
    Ended,
}

/// One line of the timeline: a step, what it does and how long it took.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// What picking it shows.
    pub key: String,
    pub tone: Tone,
    pub name: String,
    /// The workflow of an invoked run, for its chip.
    pub chip: Option<String>,
    pub note: Option<String>,
    pub verb: Option<String>,
    pub verb_tone: Tone,
    pub aside: Option<String>,
    pub duration: Option<String>,
    /// A step of a fork, hanging off the branch.
    pub sub: bool,
}

impl Line {
    fn new(key: String, tone: Tone, name: String) -> Self {
        Self {
            key,
            tone,
            name,
            chip: None,
            note: None,
            verb: None,
            verb_tone: Tone::Working,
            aside: None,
            duration: None,
            sub: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Line(Line),
    /// The head of steps that ran at once.
    Parallel {
        tone: Tone,
        running: usize,
        label: String,
        running_label: Option<String>,
        duration: String,
    },
    /// A question, answered right under its step.
    Question {
        question: Question,
        sub: bool,
    },
}

pub type Shells<'a> = &'a dyn Fn(&str) -> Option<AgentShell>;

/// The question a step waits on a person for.
fn question_of<'a>(node: &'a Node, beat: &Beat) -> Option<&'a Question> {
    (beat.kind == "ask" && beat.is_running())
        .then(|| node.questions.iter().find(|it| it.name == beat.name))
        .flatten()
}

fn beat_line(node: &Node, beat: &Beat, now_ms: i64, shells: Shells<'_>, sub: bool) -> Line {
    let under = beat.is_running();
    let failed = beat.status == "failed";
    let shell = beat
        .thread
        .as_ref()
        .and_then(|thread| shells(&thread.thread_id));
    let asks = node.questions.iter().any(|asked| asked.name == beat.name);
    let said = agent_summary(beat).0;
    let child = node.children.iter().find(|child| {
        beat.child
            .as_ref()
            .is_some_and(|it| it.run_id == child.run.run_id)
    });
    // An agent's own approval or question needs a person as much as the workflow's does.
    let agent_asks = shell
        .as_ref()
        .filter(|_| beat.kind == "agent" && under)
        .and_then(|shell| {
            if shell.asks {
                Some(copy::ASKS_YOU)
            } else if shell.waits_approval {
                Some(copy::WAITS_FOR_APPROVAL)
            } else {
                None
            }
        });
    // A question waits on a person until its step ends, answered or not.
    let needs_you = (under && (asks || beat.kind == "ask")) || agent_asks.is_some();
    let text = |it: &str| Some(it.to_owned());
    let verb = match (under, agent_asks, beat.kind.as_str()) {
        (false, _, _) => None,
        (true, Some(asked), _) => text(asked),
        (true, None, "agent") => text(if shell.as_ref().is_some_and(|it| it.starting) {
            copy::STARTING
        } else {
            copy::WORKING
        }),
        (true, None, "ask") => asks.then(|| copy::ASKS_YOU.to_owned()),
        (true, None, "sleep") => {
            let wakes = beat.detail.as_deref().and_then(date_parse);
            Some(match wakes.filter(|wakes| *wakes > now_ms) {
                Some(wakes) => {
                    copy::WAKES_IN.replace("{duration}", &duration(whole_seconds(wakes - now_ms)))
                }
                None => copy::ABOUT_TO_WAKE.to_owned(),
            })
        }
        (true, None, "wait") => text(copy::WAITING),
        (true, None, "run") => Some(child.map_or_else(|| copy::RUNNING.to_owned(), run_now)),
        (true, None, _) => text(copy::RUNNING),
    };
    let aside = if failed {
        Some(one_line(beat.detail.as_deref().unwrap_or(copy::FAILED)))
    } else if under {
        None
    } else {
        match beat.kind.as_str() {
            "agent" => said.as_deref().map(one_line),
            "ask" => Some(answer(&beat.result).map_or_else(
                || copy::NOBODY_ANSWERED.to_owned(),
                |(choice, _)| copy::YOU_SAID.replace("{choice}", &choice),
            )),
            "run" => child.map(run_now),
            "step" => result_lines(&beat.result)
                .first()
                .map(|(label, value)| match label {
                    None => value.clone(),
                    Some(label) => format!("{label}: {value}"),
                }),
            _ => None,
        }
    };
    let pauses = beat.is_pause();
    let tone = if failed {
        Tone::Failed
    } else if needs_you {
        Tone::Input
    } else if !under {
        Tone::Done
    } else if pauses {
        Tone::Quiet
    } else {
        Tone::Working
    };
    Line {
        chip: (beat.kind == "run").then(|| {
            beat.child
                .as_ref()
                .map_or_else(|| beat.name.clone(), |it| it.workflow.clone())
        }),
        note: shell
            .filter(|_| beat.kind == "agent" && (under || said.is_none()))
            .map(|shell| shell.model)
            .filter(|model| !model.is_empty()),
        verb,
        verb_tone: if needs_you {
            Tone::Input
        } else if pauses {
            Tone::Quiet
        } else {
            Tone::Working
        },
        aside,
        duration: Some(step_time(beat.elapsed())),
        sub,
        ..Line::new(
            format!("step:{}", beat.name),
            tone,
            beat.child
                .as_ref()
                .map_or_else(|| beat.name.clone(), |it| it.title.clone()),
        )
    }
}

fn end_word(status: &str) -> &'static str {
    match status {
        "completed" => copy::FINISHED,
        "stopped" => copy::STOPPED,
        "skipped" => copy::SKIPPED,
        _ => copy::CANCELLED,
    }
}

/// What the panel beside the timeline shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Shown {
    Beat {
        beat: Box<Beat>,
        /// The run paused at this step.
        paused: bool,
    },
    Quick(Vec<Step>),
    Pause,
    End,
    /// The question is answered in the timeline, and nothing led up to it.
    Asking,
    Nothing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Feed {
    pub items: Vec<Item>,
    pub shown: Shown,
    /// The key of what is shown, marked in the timeline.
    pub current: Option<String>,
    /// The key someone picked.
    pub focus: Option<String>,
    pub end_word: &'static str,
}

/// The timeline of a run with its steps, and what is shown beside it.
pub fn feed(
    node: &Node,
    steps: &[Step],
    picked: Option<&str>,
    now_ms: i64,
    shells: Shells<'_>,
) -> Feed {
    let run = &node.run;
    let ended = run.ended_at.is_some();
    let rows = build_feed(run, steps, &node.children, now_ms);
    let beats = beats_of(&rows);
    let loose: Vec<&Question> = node
        .questions
        .iter()
        .filter(|question| {
            !beats
                .iter()
                .any(|beat| question_of(node, beat) == Some(*question))
        })
        .collect();
    let paused_at = paused_beat(&rows, &run.status);
    let paused_apart = run.status == "paused" && paused_at.is_none();
    let quick_key = |steps: &[Step]| {
        format!(
            "quick:{}",
            steps.first().map_or("", |step| step.name.as_str())
        )
    };
    let mut keys: HashSet<String> = rows
        .iter()
        .filter_map(|row| match row {
            FeedRow::Quick { steps, .. } => Some(quick_key(steps)),
            _ => None,
        })
        .collect();
    keys.extend(beats.iter().map(|beat| format!("step:{}", beat.name)));
    keys.extend(loose.iter().map(|it| format!("question:{}", it.name)));
    keys.extend(paused_apart.then(|| "pause".to_owned()));
    keys.extend(ended.then(|| "end".to_owned()));
    // A run that finished opens on what it came to: its result when that says more than the
    // last answer, else the last agent's reply.
    let results = result_lines(&run.result);
    let last_answer = beats
        .iter()
        .rfind(|beat| beat.kind == "ask" && beat.status == "completed");
    let answered = last_answer.and_then(|beat| answer(&beat.result));
    let says_more = !results.is_empty()
        && !(results.len() == 1 && answered.is_some_and(|(choice, _)| results[0].1 == choice));
    let latest = |found: Vec<&Beat>| {
        found
            .into_iter()
            .reduce(|best, beat| {
                if beat.end_ms >= best.end_ms {
                    beat
                } else {
                    best
                }
            })
            .cloned()
    };
    let last_agent = latest(
        beats
            .iter()
            .copied()
            .filter(|beat| beat.kind == "agent" && beat.status == "completed")
            .collect(),
    );
    let finished = match &last_agent {
        Some(agent) if run.status == "completed" && !says_more => format!("step:{}", agent.name),
        _ => "end".to_owned(),
    };
    let picked = picked.filter(|key| keys.contains(*key));
    let focus = picked.map(str::to_owned).or_else(|| {
        if ended {
            Some(finished)
        } else {
            flow_focus(&rows, node)
        }
    });
    // A question is answered where it was asked, so beside it is what led up to it.
    let asking = focus.as_deref().is_some_and(|focus| {
        focus.starts_with("question:")
            || beats.iter().any(|beat| {
                focus.strip_prefix("step:") == Some(beat.name.as_str())
                    && (question_of(node, beat).is_some()
                        || (beat.kind == "ask" && beat.is_running()))
            })
    });
    let before = asking
        .then(|| {
            let agents = beats
                .iter()
                .copied()
                .filter(|beat| beat.kind == "agent" && !beat.is_running())
                .collect();
            latest(agents).or_else(|| {
                beats
                    .iter()
                    .rfind(|beat| !beat.is_running() && beat.kind != "ask" && !beat.is_pause())
                    .map(|beat| (*beat).clone())
            })
        })
        .flatten();
    let current = if asking {
        before.map(|beat| format!("step:{}", beat.name))
    } else {
        focus.clone()
    };
    let shown_beat = beats
        .iter()
        .find(|beat| current.as_deref() == Some(format!("step:{}", beat.name).as_str()));
    let shown_quick = rows.iter().find_map(|row| match row {
        FeedRow::Quick { steps, .. } if current.as_deref() == Some(&quick_key(steps)) => {
            Some(steps)
        }
        _ => None,
    });
    let shown = if let Some(beat) = shown_beat {
        Shown::Beat {
            beat: Box::new((*beat).clone()),
            paused: paused_at == Some(*beat),
        }
    } else if let Some(steps) = shown_quick {
        Shown::Quick(steps.clone())
    } else if asking {
        Shown::Asking
    } else if focus.as_deref() == Some("pause") {
        Shown::Pause
    } else if focus.as_deref() == Some("end") {
        Shown::End
    } else {
        Shown::Nothing
    };

    let mut items = Vec::new();
    let ask = |question: &Question, sub: bool| Item::Question {
        question: question.clone(),
        sub,
    };
    for row in &rows {
        match row {
            FeedRow::Quick {
                steps,
                start_ms,
                end_ms,
            } => {
                let names: Vec<&str> = steps.iter().map(|step| step.name.as_str()).collect();
                let name = if names.len() <= 2 {
                    names.join(" · ")
                } else {
                    copy::NAMES_AND_MORE
                        .replace("{count}", &(names.len() - 2).to_string())
                        .replace("{names}", &names[..2].join(" · "))
                };
                items.push(Item::Line(Line {
                    duration: Some(step_time((end_ms - start_ms).max(0))),
                    ..Line::new(quick_key(steps), Tone::Done, name)
                }));
            }
            FeedRow::Together(together) => {
                let running = together.iter().filter(|beat| beat.is_running()).count();
                // Steps that only sleep or wait are under way without working.
                let working = together
                    .iter()
                    .any(|beat| beat.is_running() && !beat.is_pause());
                let failed = together.iter().any(|beat| beat.status == "failed");
                let asks = together.iter().any(|beat| {
                    beat.is_running() && node.questions.iter().any(|it| it.name == beat.name)
                });
                let start = together.iter().map(|beat| beat.start_ms).min().unwrap_or(0);
                let end = together.iter().map(|beat| beat.end_ms).max().unwrap_or(0);
                items.push(Item::Parallel {
                    tone: if asks {
                        Tone::Input
                    } else if working {
                        Tone::Working
                    } else if running > 0 {
                        Tone::Quiet
                    } else if failed {
                        Tone::Failed
                    } else {
                        Tone::Done
                    },
                    running,
                    label: copy::IN_PARALLEL.replace("{count}", &together.len().to_string()),
                    running_label: working
                        .then(|| copy::COUNT_RUNNING.replace("{count}", &running.to_string())),
                    duration: step_time(if running > 0 {
                        whole_seconds(end - start)
                    } else {
                        end - start
                    }),
                });
                for beat in together {
                    items.push(Item::Line(beat_line(node, beat, now_ms, shells, true)));
                    items.extend(question_of(node, beat).map(|it| ask(it, true)));
                }
            }
            FeedRow::Beat(beat) => {
                items.push(Item::Line(beat_line(node, beat, now_ms, shells, false)));
                items.extend(question_of(node, beat).map(|it| ask(it, false)));
            }
        }
    }
    for question in loose {
        items.push(Item::Line(Line {
            verb: Some(copy::ASKS_YOU.to_owned()),
            verb_tone: Tone::Input,
            ..Line::new(
                format!("question:{}", question.name),
                Tone::Input,
                question.name.clone(),
            )
        }));
        items.push(ask(question, false));
    }
    if paused_apart {
        items.push(Item::Line(Line::new(
            "pause".to_owned(),
            Tone::Failed,
            copy::PAUSED.to_owned(),
        )));
    }
    // A finished run needs no closing row: the header says so, and the last step is the end.
    if ended && run.status != "completed" {
        items.push(Item::Line(Line {
            aside: run.detail.clone(),
            ..Line::new(
                "end".to_owned(),
                Tone::Ended,
                end_word(&run.status).to_owned(),
            )
        }));
    }
    Feed {
        items,
        shown,
        current,
        focus: picked.map(str::to_owned),
        end_word: end_word(&run.status),
    }
}
